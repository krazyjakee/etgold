//! Deterministic scatter of trees, rocks and bushes over the Iron Valley terrain.
//!
//! Forest groves and open woodland follow a low-frequency noise density mask, tree lines and
//! hedges follow the roads, orchards and shrubs gather around farm buildings, and boulders
//! favour slopes, ridges and the mountain rim. Roads, the river bed, HQ / village pads, building
//! plots, fields, bridge approaches and caller-supplied keep-out circles (spawns, vehicle pads,
//! capture points) stay clear. Bases are sunk below the lowest terrain sample under the
//! footprint.

mod features;
mod geology;

use glam::{Vec2, Vec3};

use super::IRON_VALLEY_HALF_EXTENT as HALF;
use super::fieldcraft::{self, FieldPlan};
use super::props::PropKind;
use super::terrain::{
    CrossingKind, RIVER_WATER_Z, Terrain, channel_depth, gully_weight, playable_bounds,
    river_beach_weight, river_carve_weight, river_x,
};
use crate::noise::{fbm, hash_u32, hash2_unit};

/// Target maximum counts.
pub(super) const MAX_TREES: usize = 1_500;
pub(super) const MAX_ROCKS: usize = 700;
pub(super) const MAX_RIVER_ROCKS: usize = 360;
pub(super) const MAX_BUSHES: usize = 1_000;
pub(super) const MAX_FERNS: usize = 1_000;
pub(super) const MAX_REEDS: usize = 700;
pub(super) const MAX_LOGS: usize = 220;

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
    plan: &'a FieldPlan,
    /// Field-lattice area (inside the mountain rim): woods follow parcels there.
    lattice: (Vec2, Vec2),
}

impl Ctx<'_> {
    /// Whether `p` lies in the parcel-lattice part of the valley.
    fn in_lattice(&self, p: Vec2) -> bool {
        let (lo, hi) = self.lattice;
        p.x > lo.x && p.y > lo.y && p.x < hi.x && p.y < hi.y
    }

    /// Whether `p` is clear of every spawn / pad / capture keep-out circle.
    fn keep_ok(&self, p: Vec2, r: f32) -> bool {
        !self
            .keep_out
            .iter()
            .any(|&(c, rad)| (p - c).length() < rad + r)
    }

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
            || self
                .t
                .craters
                .iter()
                .any(|cr| (cr.center - p).length() < cr.radius * 0.96 + r)
            || self.plan.blocked(p, r + 24.0)
        {
            return false;
        }
        if self.t.bridges.iter().any(|b| {
            let mid = (b.a + b.b) * 0.5;
            (p - mid).length() < (b.b - b.a).length() * 0.5 + 500.0
        }) || self
            .t
            .crossings
            .iter()
            .any(|c| (p - c.center).length() < c.half_width + 260.0 + r)
        {
            return false;
        }
        !self
            .keep_out
            .iter()
            .any(|&(c, rad)| (p - c).length() < rad + r)
    }

    /// Whether a riverbank plant of radius `r` fits along the earthen water's edge.
    fn clear_bank(&self, p: Vec2, r: f32) -> bool {
        let lim = HALF - 600.0;
        if p.x.abs() > lim || p.y.abs() > lim {
            return false;
        }
        if self.t.road_clear.sample(p.x, p.y) < 40.0 + r || self.t.pad.sample(p.x, p.y) > 0.25 {
            return false;
        }
        let z = self.t.height.sample(p.x, p.y);
        if !(RIVER_WATER_Z - 6.0..=RIVER_WATER_Z + 125.0).contains(&z) {
            return false;
        }
        if self.t.height.normal(p.x, p.y).z < 0.40 {
            return false;
        }
        if self.t.plots.iter().any(|pl| pl.obb().contains(p, r + 48.0))
            || self.t.obstacles.iter().any(|o| o.contains(p, r + 32.0))
        {
            return false;
        }
        if self.t.bridges.iter().any(|b| {
            let mid = (b.a + b.b) * 0.5;
            (p - mid).length() < (b.b - b.a).length() * 0.5 + 220.0
        }) {
            return false;
        }
        !self
            .keep_out
            .iter()
            .any(|&(c, rad)| (p - c).length() < rad + r)
    }

    /// Whether a riverbank boulder of radius `r` fits along the shoreline or lower bank without
    /// obstructing roads, bridges, building plots, spawns, or the walkable centre of a beach.
    fn clear_river_rock(&self, p: Vec2, r: f32) -> bool {
        let lim = HALF - 600.0;
        if p.x.abs() > lim || p.y.abs() > lim {
            return false;
        }
        if self.t.road_clear.sample(p.x, p.y) < 72.0 + r || self.t.pad.sample(p.x, p.y) > 0.25 {
            return false;
        }
        // Keep the open walkable lane of every beach off-ramp clear; rocks only frame beach flanks.
        if river_beach_weight(p.x, p.y) > 0.42
            || self.t.height.normal(p.x, p.y).z < 0.55
            || self.t.crossings.iter().any(|c| {
                c.kind != CrossingKind::Beach && (p - c.center).length() < c.half_width + 220.0
            })
        {
            return false;
        }
        let z = self.t.height.sample(p.x, p.y);
        if !(RIVER_WATER_Z - 26.0..=RIVER_WATER_Z + 170.0).contains(&z) {
            return false;
        }
        if self.t.plots.iter().any(|pl| pl.obb().contains(p, r + 56.0))
            || self.t.obstacles.iter().any(|o| o.contains(p, r + 40.0))
        {
            return false;
        }
        if self.t.bridges.iter().any(|b| {
            let mid = (b.a + b.b) * 0.5;
            (p - mid).length() < (b.b - b.a).length() * 0.5 + 280.0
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
    let (plo, phi) = playable_bounds();
    let ctx = Ctx {
        t,
        keep_out,
        plan: fieldcraft::plan(t),
        lattice: (plo + Vec2::splat(500.0), phi - Vec2::splat(500.0)),
    };
    let mut trees = Vec::new();
    // Woods: lattice parcels filled edge to edge (crisp straight edges); outside the lattice
    // (mountain rim) the noise mask still drives natural forest.
    for (p, h) in jittered(250.0, 101) {
        let wood = if ctx.in_lattice(p) {
            ctx.plan.is_wood(p) && unit(h) < 0.86
        } else {
            forest_mask(p.x, p.y) > 0.42 && unit(h) < 0.85
        };
        if wood {
            push_tree(&ctx, &mut trees, p, h);
        }
    }
    // Open woodland: rim and steep hillsides only (the open valley floor is fields).
    for (p, h) in jittered(720.0, 102) {
        let f = forest_mask(p.x, p.y);
        let hillside = !ctx.in_lattice(p) || t.height.normal(p.x, p.y).z < 0.9;
        if hillside && f > 0.12 && f <= 0.42 && unit(h) < 0.55 {
            push_tree(&ctx, &mut trees, p, h);
        }
    }
    // A few lone field trees (most trees now stand in woods, copses, belts and hedgerows).
    for (p, h) in jittered(2_000.0, 103) {
        if unit(h) < 0.08 {
            push_tree(&ctx, &mut trees, p, h);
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

    // Fieldcraft: hedgerows, belts, copses and room / roadside cover (never thinned).
    let mut field_props = Vec::new();
    features::push_fieldcraft(&ctx, &mut field_props);

    // Rocks on slopes, ridges, rims, riverbank outcrops, and gorge rockfall + conifers.
    let (rocks, pocket_centers, gorge_trees) = geology::scatter_rocks_and_gorge(&ctx);
    trees.extend(gorge_trees);

    // Bushes: forest edges, road verges, around buildings.
    let mut bushes = Vec::new();
    let push_bush = |out: &mut Vec<Scattered>, p: Vec2, h: u32| {
        if !ctx.clear(p, 48.0, 40.0, 0.84) {
            return;
        }
        let kind = if h.is_multiple_of(3) {
            PropKind::BushLow
        } else {
            PropKind::BushRound
        };
        let scale = 0.7 + 0.7 * unit(hash_u32(h ^ 0x6060));
        let foot_r = kind.half_footprint().length() * scale;
        let z = ctx.ground(p, foot_r) - 6.0 * scale;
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
        let gw = gully_weight(p.x, p.y);
        let edge = if ctx.in_lattice(p) {
            ctx.plan.is_wood(p) && unit(h) < 0.12
        } else {
            (0.22..0.52).contains(&f) && unit(h) < 0.32
        };
        if edge || (gw > 0.25 && unit(h) < 0.45) {
            push_bush(&mut bushes, p, h);
        }
    }
    // Shrubs and bramble skirting boulder cover pockets & field borders.
    for (pi, &(pc, pr)) in pocket_centers.iter().enumerate() {
        for k in 0..2u32 {
            let h = hash_u32(pi as u32 * 53 + k + 0x5100);
            if unit(h) < 0.72 {
                let ang = unit(h ^ 0x13) * std::f32::consts::TAU;
                let q = pc + Vec2::new(ang.cos(), ang.sin()) * (pr + 55.0 + unit(h ^ 0x29) * 85.0);
                push_bush(&mut bushes, q, h);
            }
        }
    }
    for (fi, field) in t.fields.iter().enumerate() {
        let u = field.obb.u;
        let v = u.perp();
        for side in [-1.0_f32, 1.0] {
            for k in -2..=2 {
                let seed = ((fi as u32) * 97) ^ ((k + 10) as u32) ^ if side > 0.0 { 1 } else { 2 };
                let h = hash_u32(seed);
                if unit(h) < 0.55 {
                    let q = field.obb.c
                        + u * (k as f32 * (field.obb.half.x * 0.38))
                        + v * side * (field.obb.half.y + 38.0 + unit(h ^ 7) * 32.0);
                    push_bush(&mut bushes, q, h);
                }
            }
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

    // Ferns & bracken clumps: woodland floor, boulder pocket skirts, and drainage gullies.
    let mut ferns = Vec::new();
    let push_fern = |out: &mut Vec<Scattered>, p: Vec2, h: u32| {
        if !ctx.clear(p, 28.0, 28.0, 0.72) {
            return;
        }
        let scale = 0.75 + 0.65 * unit(hash_u32(h ^ 0xfe12));
        let z = ctx.ground(p, 20.0 * scale) - 4.0;
        out.push(Scattered {
            kind: PropKind::FernClump,
            pos: p.extend(z),
            angles: [0.0, (unit(hash_u32(h ^ 0xfe34)) * 360.0).round(), 0.0],
            scale: (scale * 100.0).round() / 100.0,
            priority: hash_u32(h ^ 0xfe56),
        });
    };
    for (p, h) in jittered(260.0, 401) {
        let f = forest_mask(p.x, p.y);
        let gw = gully_weight(p.x, p.y);
        let woodland = if ctx.in_lattice(p) {
            ctx.plan.is_wood(p)
        } else {
            f > 0.20
        };
        let prob = if woodland {
            0.38
        } else if gw > 0.20 {
            0.42
        } else {
            0.04
        };
        if unit(h) < prob {
            push_fern(&mut ferns, p, h);
        }
    }
    for (pi, &(pc, pr)) in pocket_centers.iter().enumerate() {
        for k in 0..3u32 {
            let h = hash_u32(pi as u32 * 71 + k + 0xf00d);
            let ang = unit(h ^ 0x41) * std::f32::consts::TAU;
            let q = pc + Vec2::new(ang.cos(), ang.sin()) * (pr + 35.0 + unit(h ^ 0x82) * 90.0);
            push_fern(&mut ferns, q, h);
        }
    }
    thin(&mut ferns, MAX_FERNS);

    let reeds = geology::scatter_reeds(&ctx);

    // Fallen oak trunks in forest interiors, woodland edges, and gullies for crouch/prone cover.
    let mut logs = Vec::new();
    for (p, h) in jittered(680.0, 501) {
        let f = forest_mask(p.x, p.y);
        let gw = gully_weight(p.x, p.y);
        let woodland = if ctx.in_lattice(p) {
            ctx.plan.is_wood(p)
        } else {
            f > 0.14
        };
        if (woodland && unit(h) < 0.28) || (gw > 0.35 && unit(h) < 0.24) {
            let scale = 0.85 + 0.40 * unit(hash_u32(h ^ 0x1095));
            let r = 96.0 * scale;
            if ctx.clear(p, r, 70.0, 0.80) {
                let z = ctx.ground(p, 56.0 * scale) - 3.0;
                logs.push(Scattered {
                    kind: PropKind::FallenLog,
                    pos: p.extend(z),
                    angles: [0.0, (unit(hash_u32(h ^ 0x2095)) * 360.0).round(), 0.0],
                    scale: (scale * 100.0).round() / 100.0,
                    priority: hash_u32(h ^ 0x3095),
                });
            }
        }
    }
    thin(&mut logs, MAX_LOGS);

    let mut all = trees;
    all.extend(rocks);
    all.extend(bushes);
    all.extend(ferns);
    all.extend(reeds);
    all.extend(logs);
    all.extend(field_props);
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
