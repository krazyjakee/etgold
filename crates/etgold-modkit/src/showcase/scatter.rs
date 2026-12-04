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
use super::fieldcraft::{self, FeatureKind, FieldPlan, HEDGE_LEN};
use super::props::PropKind;
use super::river;
use super::terrain::{
    CrossingKind, RIVER_END_Y, RIVER_WATER_Z, Terrain, channel_depth, gully_weight,
    playable_bounds, river_beach_weight, river_carve_weight, river_x,
};
use crate::noise::{fbm, hash_u32, hash2_unit, smoothstep};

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
    push_fieldcraft(&ctx, &mut field_props);

    // Rocks on slopes, ridges, rims and clustered boulder cover pockets across open hills.
    let mut rocks = Vec::new();
    let mut pocket_centers: Vec<(Vec2, f32)> = Vec::new();
    let push_rock =
        |out: &mut Vec<Scattered>, p: Vec2, h: u32, scale: f32, prio_salt: u32| -> Option<f32> {
            let kind = rock_kind(p, h);
            let half = kind.half_footprint() * scale;
            let r = half.length();
            // Keep rocks off sheer cliffs (nz < 0.72) so boulders never overhang vertical slopes.
            if !ctx.clear(p, r * 0.85, 80.0, 0.72) {
                return None;
            }
            let yaw_deg = (unit(hash_u32(h ^ 0x5151)) * 360.0).round();
            let yaw = yaw_deg.to_radians();
            let fwd = Vec2::new(yaw.cos(), yaw.sin());
            let left = fwd.perp();
            let h_f = t.height.sample((p + fwd * half.x).x, (p + fwd * half.x).y);
            let h_b = t.height.sample((p - fwd * half.x).x, (p - fwd * half.x).y);
            let h_l = t
                .height
                .sample((p + left * half.y).x, (p + left * half.y).y);
            let h_r = t
                .height
                .sample((p - left * half.y).x, (p - left * half.y).y);
            let u = unit(hash_u32(h ^ 0x9999));
            let v = unit(hash_u32(h ^ 0x3131));
            let pitch_deg = (-(h_f - h_b).atan2(2.0 * half.x).to_degrees() * 0.75
                + (u - 0.5) * 8.0)
                .clamp(-24.0, 24.0)
                .round();
            let roll_deg = ((h_l - h_r).atan2(2.0 * half.y).to_degrees() * 0.75 + (v - 0.5) * 8.0)
                .clamp(-24.0, 24.0)
                .round();
            let (sp, cp) = pitch_deg.to_radians().sin_cos();
            let (sr, cr) = roll_deg.to_radians().sin_cos();
            let mut req_z = t.height.sample(p.x, p.y);
            for &sx in &[-1.0f32, 0.0, 1.0] {
                for &sy in &[-1.0f32, 0.0, 1.0] {
                    let lx = sx * half.x;
                    let ly = sy * half.y;
                    let q = p + fwd * lx + left * ly;
                    let gh = t.height.sample(q.x, q.y);
                    let base_dz = -lx * sp + ly * sr * cp - 8.0 * scale * cr * cp;
                    req_z = req_z.min(gh - base_dz);
                }
            }
            let z = req_z - 4.0 * scale;
            out.push(Scattered {
                kind,
                pos: p.extend(z),
                angles: [pitch_deg, yaw_deg, roll_deg],
                scale: (scale * 100.0).round() / 100.0,
                priority: hash_u32(h ^ prio_salt),
            });
            Some(r)
        };

    for (p, h) in jittered(500.0, 201) {
        let z = t.height.sample(p.x, p.y);
        let nz = t.height.normal(p.x, p.y).z;
        let cluster = smoothstep(0.18, 0.45, fbm(p.x / 3_000.0, p.y / 3_000.0, 3, 0.5, 35));
        let open_hill =
            smoothstep(280.0, 620.0, z) * (1.0 - smoothstep(0.1, 0.4, forest_mask(p.x, p.y)));
        let prob = 0.04
            + 0.52 * smoothstep(0.97, 0.80, nz)
            + 0.35 * smoothstep(800.0, 1_700.0, z)
            + 0.30 * cluster
            + 0.16 * open_hill;
        if unit(h) >= prob {
            continue;
        }
        let scale = (0.65 + unit(hash_u32(h ^ 0x4444)).powf(1.6)).min(1.45);
        let Some(r) = push_rock(&mut rocks, p, h, scale, 0x2468) else {
            continue;
        };

        // Satellite boulders around prominent rocks to form squad-sized cover pockets.
        if scale >= 0.85 {
            pocket_centers.push((p, r));
            let sats = 1 + (hash_u32(h ^ 0x1122) % 3) as usize;
            for k in 0..sats {
                let hk = hash_u32(h ^ (k as u32 + 1).wrapping_mul(0x9e37_79b9));
                let ang = unit(hk) * std::f32::consts::TAU;
                let dist = r + 75.0 + unit(hk ^ 0xaa) * 140.0;
                let q = p + Vec2::new(ang.cos(), ang.sin()) * dist;
                let s_scale = (0.45 + unit(hk ^ 0xbb) * 0.45) * scale;
                push_rock(&mut rocks, q, hk, s_scale, 0x3579);
            }
        }
    }
    thin(&mut rocks, MAX_ROCKS);

    // Riverbank boulders, mossy rocks framing beach coves, and dense gorge rockfall + conifers
    // sealing both north and south ends of the river behind the barbed-wire barriers.
    let mut river_rocks = Vec::new();
    let push_river_rock =
        |out: &mut Vec<Scattered>, mut p: Vec2, h: u32, scale: f32, force_gorge: bool| {
            let kind = match hash_u32(h ^ 0x7171) % 3 {
                0 => PropKind::RockMossy,
                1 => PropKind::RockBoulder,
                _ => PropKind::RockSlab,
            };
            let half = kind.half_footprint() * scale;
            let r = half.length();
            if force_gorge {
                // Keep gorge rockfall hulls strictly behind the river-end `common/clip` barrier.
                let sign = p.y.signum();
                let y_bar = sign * RIVER_END_Y;
                let dx_dy = (river_x(y_bar + 128.0) - river_x(y_bar - 128.0)) / 256.0;
                let out_dir = Vec2::new(sign * dx_dy, sign).normalize();
                let bar_base = Vec2::new(river_x(y_bar), y_bar);
                let min_along = 120.0 + r;
                let along = (p - bar_base).dot(out_dir);
                if along < min_along {
                    p += out_dir * (min_along - along);
                }
                if p.x.abs() > HALF - 400.0 || p.y.abs() > HALF - 400.0 {
                    return;
                }
            } else if !ctx.clear_river_rock(p, r * 0.75) {
                return;
            }
            let yaw_deg = (unit(hash_u32(h ^ 0x5151)) * 360.0).round();
            let pitch_deg = ((unit(hash_u32(h ^ 0x9999)) - 0.5) * 14.0).round();
            let roll_deg = ((unit(hash_u32(h ^ 0x3131)) - 0.5) * 14.0).round();
            // Sink into the lowest bank sample under the whole footprint (no overhangs).
            let z = ctx.ground(p, r * 0.95) - 18.0 * scale;
            out.push(Scattered {
                kind,
                pos: p.extend(z),
                angles: [pitch_deg, yaw_deg, roll_deg],
                scale: (scale * 100.0).round() / 100.0,
                priority: hash_u32(h ^ 0x4242),
            });
        };

    let mut y_rk = -RIVER_END_Y + 350.0;
    let mut rk_idx = 0u32;
    while y_rk <= RIVER_END_Y - 350.0 {
        let rx = river_x(y_rk);
        for side in [-1.0_f32, 1.0] {
            let h =
                hash_u32(rk_idx.wrapping_mul(0x9e37_79b9) ^ if side > 0.0 { 0x301 } else { 0x602 });
            // Probe outward from the river channel to find the water's edge and lower bank.
            let mut shore_off = None;
            for step in 0..16 {
                let probe = 190.0 + step as f32 * 28.0;
                let pz = t.height.sample(rx + side * probe, y_rk);
                if (RIVER_WATER_Z - 14.0..=RIVER_WATER_Z + 85.0).contains(&pz) {
                    shore_off = Some(probe);
                    break;
                }
            }
            let Some(off) = shore_off else {
                continue;
            };
            let base_p = Vec2::new(
                rx + side * (off + (unit(h ^ 0x19) - 0.35) * 90.0),
                y_rk + (unit(h ^ 0x2a) - 0.5) * 120.0,
            );
            let bw = river_beach_weight(base_p.x, base_p.y);
            // Favour rocky outcrops framing beach flanks (`0.05..=0.42`) and varied shoreline banks.
            let prob = if (0.05..=0.42).contains(&bw) {
                0.78
            } else {
                0.48
            };
            if unit(h) < prob {
                let scale = 0.55 + 0.72 * unit(hash_u32(h ^ 0x3b));
                push_river_rock(&mut river_rocks, base_p, h, scale, false);
                if unit(hash_u32(h ^ 0x4c)) < 0.45 {
                    let h2 = hash_u32(h ^ 0x5d5d);
                    let ang = unit(h2) * std::f32::consts::TAU;
                    let sat =
                        base_p + Vec2::new(ang.cos(), ang.sin()) * (65.0 + 65.0 * unit(h2 ^ 7));
                    let s_scale = (0.45 + 0.35 * unit(h2 ^ 13)) * scale;
                    push_river_rock(&mut river_rocks, sat, h2, s_scale, false);
                }
            }
        }
        y_rk += 220.0;
        rk_idx += 1;
    }
    thin(&mut river_rocks, MAX_RIVER_ROCKS);

    // Massive gorge boulders & dense conifers sealing both north and south river ends behind the
    // barbed-wire barriers so sightlines never reach the map border.
    let mut gorge_rocks = Vec::new();
    let mut gorge_trees = Vec::new();
    for (ei, sign) in [-1.0_f32, 1.0].into_iter().enumerate() {
        for row in 0..7u32 {
            let y = sign * (RIVER_END_Y + 260.0 + row as f32 * 310.0);
            let rx = river_x(y);
            for col in -5..=5i32 {
                let h = hash_u32(
                    ((ei as u32) * 1_009) ^ (row * 97) ^ (((col + 16) as u32) * 31) ^ 0x6046_e001,
                );
                let x = rx + col as f32 * 220.0 + (unit(h) - 0.5) * 110.0;
                let p = Vec2::new(x, y + (unit(h ^ 0x17) - 0.5) * 120.0);
                if p.x.abs() > HALF - 400.0 || p.y.abs() > HALF - 400.0 {
                    continue;
                }
                let scale = 1.65 + 1.65 * unit(hash_u32(h ^ 0x28));
                push_river_rock(&mut gorge_rocks, p, h, scale, true);
            }
        }
        for row in 0..8u32 {
            let y = sign * (RIVER_END_Y + 350.0 + row as f32 * 360.0);
            let rx = river_x(y);
            for col in -6..=6i32 {
                let h = hash_u32(
                    ((ei as u32) * 2_017) ^ (row * 131) ^ (((col + 20) as u32) * 43) ^ 0x71ee_6046,
                );
                let x = rx + col as f32 * 340.0 + (unit(h) - 0.5) * 150.0;
                let p = Vec2::new(x, y + (unit(h ^ 0x39) - 0.5) * 150.0);
                if p.x.abs() > HALF - 450.0 || p.y.abs() > HALF - 450.0 {
                    continue;
                }
                let z = t.height.sample(p.x, p.y);
                if !(RIVER_WATER_Z + 95.0..=2_300.0).contains(&z) || unit(h ^ 0x55) > 0.72 {
                    continue;
                }
                let kind = if h & 1 == 0 {
                    PropKind::TreeTall
                } else {
                    PropKind::TreeWide
                };
                let scale = 0.95 + 0.55 * unit(hash_u32(h ^ 0x66));
                let gz = ctx.ground(p, 24.0 * scale) - 8.0;
                gorge_trees.push(Scattered {
                    kind,
                    pos: p.extend(gz),
                    angles: [0.0, (h % 4) as f32 * 90.0, 0.0],
                    scale: (scale * 100.0).round() / 100.0,
                    priority: hash_u32(h ^ 0x77),
                });
            }
        }
    }
    rocks.extend(river_rocks);
    rocks.extend(gorge_rocks);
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

    // Riverbank cattails & sedge reeds along the meandering shoreline shelves and banks (kept
    // inside the playable river and framing rather than blocking the pebble beaches).
    let mut reeds = Vec::new();
    let mut y_r = -RIVER_END_Y + 200.0;
    let mut r_idx = 0u32;
    while y_r <= RIVER_END_Y - 200.0 {
        let rx = river_x(y_r);
        for side in [-1.0_f32, 1.0] {
            let h =
                hash_u32(r_idx.wrapping_mul(0x9e37_79b9) ^ if side > 0.0 { 0x11 } else { 0x22 });
            if unit(h) < 0.78 {
                let mut found_bank = None;
                for step in 0..16 {
                    let probe_off = 185.0 + step as f32 * 26.0;
                    let pz = t.height.sample(rx + side * probe_off, y_r);
                    if (RIVER_WATER_Z - 2.0..=RIVER_WATER_Z + 48.0).contains(&pz) {
                        found_bank = Some(probe_off + 10.0 * unit(h ^ 0x33));
                        break;
                    }
                }
                let bank_off = found_bank.unwrap_or_else(|| 250.0 + unit(h ^ 0x33) * 140.0);
                let base_p = Vec2::new(rx + side * bank_off, y_r + (unit(h ^ 0x44) - 0.5) * 80.0);
                let clump_n = 3 + (h % 3) as usize;
                for k in 0..clump_n {
                    let hk = hash_u32(h ^ (k as u32).wrapping_mul(0x045d_9f3b));
                    let q =
                        base_p + Vec2::new((unit(hk) - 0.5) * 75.0, (unit(hk ^ 9) - 0.5) * 100.0);
                    if river_beach_weight(q.x, q.y) <= 0.50 && ctx.clear_bank(q, 20.0) {
                        let scale = 0.85 + 0.55 * unit(hk ^ 0x55);
                        let z = ctx.ground(q, 14.0 * scale) - 8.0;
                        reeds.push(Scattered {
                            kind: PropKind::RiverReeds,
                            pos: q.extend(z),
                            angles: [0.0, (unit(hk ^ 0x66) * 360.0).round(), 0.0],
                            scale: (scale * 100.0).round() / 100.0,
                            priority: hash_u32(hk ^ 0x77),
                        });
                    }
                }
            }
        }
        y_r += 130.0;
        r_idx += 1;
    }
    thin(&mut reeds, MAX_REEDS);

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

/// Authored hedgerow props `(full, gate gap)` (`None`: rows of `bush_round` stand in).
const HEDGEROW: Option<(PropKind, PropKind)> = Some((PropKind::Hedgerow, PropKind::HedgerowGap));

/// Generic prop at `p` (yaw in degrees), grounded at the lowest sample under radius `r`.
#[allow(clippy::too_many_arguments)]
fn prop_at(
    ctx: &Ctx<'_>,
    kind: PropKind,
    p: Vec2,
    yaw_deg: f32,
    scale: f32,
    r: f32,
    sink: f32,
    h: u32,
) -> Scattered {
    let z = ctx.ground(p, r) - sink;
    Scattered {
        kind,
        pos: p.extend(z),
        angles: [0.0, yaw_deg.round(), 0.0],
        scale: (scale * 100.0).round() / 100.0,
        priority: h,
    }
}

/// Materialise the fieldcraft plan: hedgerows, belt / standard trees, wood-edge skirts, copses
/// and room / roadside cover features.
fn push_fieldcraft(ctx: &Ctx<'_>, out: &mut Vec<Scattered>) {
    let t = ctx.t;
    let plan = ctx.plan;
    let yaw_of = |d: Vec2| d.y.atan2(d.x).to_degrees();
    // Hedgerows.
    for hp in &plan.hedges {
        let ends = [
            hp.c - hp.dir * (HEDGE_LEN * 0.5),
            hp.c + hp.dir * (HEDGE_LEN * 0.5),
        ];
        if !ctx.keep_ok(hp.c, 80.0) || ends.iter().any(|e| !ctx.keep_ok(*e, 60.0)) {
            continue;
        }
        if let Some((full, gate)) = HEDGEROW {
            let hf = t.height.sample(ends[1].x, ends[1].y);
            let hb = t.height.sample(ends[0].x, ends[0].y);
            let pitch = -(hf - hb).atan2(HEDGE_LEN).to_degrees();
            let mid_line = (hf + hb) * 0.5;
            let mut dz = 0.0f32;
            for f in [-0.5f32, -0.25, 0.0, 0.25, 0.5] {
                let q = hp.c + hp.dir * (HEDGE_LEN * f);
                let line = mid_line + (hf - hb) * f;
                dz = dz.min(t.height.sample(q.x, q.y) - line);
            }
            let flip = if hp.hash & 1 == 0 { 0.0 } else { 180.0 };
            out.push(Scattered {
                kind: if hp.gate { gate } else { full },
                pos: hp.c.extend(mid_line + dz - 8.0),
                angles: [
                    if flip == 0.0 { pitch } else { -pitch }.round(),
                    (yaw_of(hp.dir) + flip).round(),
                    0.0,
                ],
                scale: 1.0,
                priority: hp.hash,
            });
        } else {
            // Stand-in: a dense row of round bushes with low filler.
            for k in 0..3u32 {
                let hk = hash_u32(hp.hash ^ k.wrapping_mul(0x3c6e_f372));
                if hp.gate && k == 1 {
                    continue;
                }
                let along = (k as f32 - 1.0) * (HEDGE_LEN / 3.0) + (unit(hk) - 0.5) * 24.0;
                let q = hp.c + hp.dir * along + hp.dir.perp() * ((unit(hk ^ 1) - 0.5) * 30.0);
                let s = 1.45 + 0.3 * unit(hk ^ 2);
                out.push(prop_at(
                    ctx,
                    PropKind::BushRound,
                    q,
                    unit(hk ^ 3) * 360.0,
                    s,
                    50.0 * s,
                    8.0 * s,
                    hk,
                ));
            }
        }
    }
    // Belt trees and hedgerow standards.
    for &(p, h) in &plan.belt_trees {
        push_tree(ctx, out, p, h);
    }
    for &(p, h) in &plan.skirt_bushes {
        if ctx.clear(p, 40.0, 40.0, 0.82) {
            let s = 0.9 + 0.5 * unit(hash_u32(h ^ 0x6060));
            let kind = if h.is_multiple_of(4) {
                PropKind::BushLow
            } else {
                PropKind::BushRound
            };
            out.push(prop_at(
                ctx,
                kind,
                p,
                unit(h ^ 9) * 360.0,
                s,
                50.0 * s,
                6.0 * s,
                h,
            ));
        }
    }
    // Stepping stones at fords and cobbles at bank exits (positions from `river.rs`).
    for (k, (kind, pos, yaw, scale)) in river::crossing_dressing(t).into_iter().enumerate() {
        if ctx.keep_ok(Vec2::new(pos.x, pos.y), 40.0) {
            out.push(Scattered {
                kind,
                pos,
                angles: [0.0, yaw.round(), 0.0],
                scale: (scale * 100.0).round() / 100.0,
                priority: hash_u32(k as u32 ^ 0x5701),
            });
        }
    }
    // Room and roadside cover features.
    for f in &plan.features {
        let h = f.hash;
        let along = f.dir;
        let across = along.perp();
        match f.kind {
            FeatureKind::Copse => {
                let n = 3 + (h % 3);
                let rad = 200.0 + unit(h ^ 0x10) * 160.0;
                for k in 0..n {
                    let hk = hash_u32(h ^ (k + 1).wrapping_mul(0x9e37_79b9));
                    let a = unit(hk) * std::f32::consts::TAU;
                    let d = rad * unit(hk ^ 0x2).sqrt();
                    push_tree(ctx, out, f.p + Vec2::new(a.cos(), a.sin()) * d, hk);
                }
                for k in 0..3u32 {
                    let hk = hash_u32(h ^ (k + 31).wrapping_mul(0x85eb_ca6b));
                    let a = unit(hk) * std::f32::consts::TAU;
                    let q = f.p + Vec2::new(a.cos(), a.sin()) * (rad + 70.0 + unit(hk ^ 4) * 60.0);
                    if ctx.clear(q, 40.0, 40.0, 0.82) {
                        let s = 0.9 + 0.5 * unit(hk ^ 5);
                        out.push(prop_at(
                            ctx,
                            PropKind::BushRound,
                            q,
                            unit(hk ^ 6) * 360.0,
                            s,
                            50.0 * s,
                            6.0 * s,
                            hk,
                        ));
                    }
                }
            }
            FeatureKind::Haystacks => {
                let n = 2;
                for k in 0..n {
                    let hk = hash_u32(h ^ (k as u32 + 3).wrapping_mul(0x27d4_eb2d));
                    let q = f.p
                        + along * ((k as f32 - (n - 1) as f32 * 0.5) * 250.0)
                        + across * ((unit(hk) - 0.5) * 80.0);
                    if ctx.clear(q, 80.0, 120.0, 0.9) {
                        out.push(prop_at(
                            ctx,
                            PropKind::Haystack,
                            q,
                            unit(hk ^ 1) * 360.0,
                            1.0,
                            70.0,
                            6.0,
                            hk,
                        ));
                    }
                }
            }
            FeatureKind::RuinedWall => {
                let n = 1 + i32::from(h.is_multiple_of(5));
                for k in 0..n {
                    let hk = hash_u32(h ^ (k as u32 + 9).wrapping_mul(0x1656_67b1));
                    let skew = (unit(hk) - 0.5) * 0.5;
                    let d = (along * skew.cos() + across * skew.sin()).normalize_or_zero();
                    let q = f.p + along * (k as f32 * 250.0);
                    if ctx.clear(q, 50.0, 80.0, 0.88)
                        && ctx.clear(q + d * 100.0, 20.0, 60.0, 0.8)
                        && ctx.clear(q - d * 100.0, 20.0, 60.0, 0.8)
                    {
                        out.push(prop_at(
                            ctx,
                            PropKind::StoneWallRuined,
                            q,
                            yaw_of(d),
                            1.0,
                            110.0,
                            4.0,
                            hk,
                        ));
                    }
                }
            }
            FeatureKind::LogPile => {
                if ctx.clear(f.p, 60.0, 80.0, 0.9) {
                    out.push(prop_at(
                        ctx,
                        PropKind::TimberLogPile,
                        f.p,
                        yaw_of(along),
                        1.0,
                        70.0,
                        3.0,
                        h,
                    ));
                }
                let q = f.p + across * 150.0 + along * 60.0;
                if ctx.clear(q, 60.0, 80.0, 0.85) {
                    let yaw = yaw_of(along) + (unit(h ^ 7) - 0.5) * 70.0;
                    out.push(prop_at(
                        ctx,
                        PropKind::FallenLog,
                        q,
                        yaw,
                        1.0,
                        56.0,
                        3.0,
                        h ^ 7,
                    ));
                }
            }
            FeatureKind::FieldTree => {
                let q = f.p;
                let s = 1.1 + 0.25 * unit(h ^ 0x44);
                if ctx.clear(q, 60.0, 60.0, 0.85) {
                    out.push(prop_at(
                        ctx,
                        PropKind::TreeLarge,
                        q,
                        (h % 4) as f32 * 90.0,
                        s,
                        24.0 * s,
                        6.0,
                        h,
                    ));
                }
                for k in 0..3u32 {
                    let hk = hash_u32(h ^ (k + 50));
                    let a = unit(hk) * std::f32::consts::TAU;
                    let b = q + Vec2::new(a.cos(), a.sin()) * (190.0 + unit(hk ^ 1) * 60.0);
                    if ctx.clear(b, 40.0, 40.0, 0.82) {
                        out.push(prop_at(
                            ctx,
                            PropKind::BushRound,
                            b,
                            unit(hk ^ 2) * 360.0,
                            1.0,
                            50.0,
                            6.0,
                            hk,
                        ));
                    }
                }
            }
            FeatureKind::Boulders => {
                let n = 2 + (h % 2);
                for k in 0..n {
                    let hk = hash_u32(h ^ (k + 70).wrapping_mul(0x7feb_352d));
                    let a = unit(hk) * std::f32::consts::TAU;
                    let q = f.p
                        + Vec2::new(a.cos(), a.sin())
                            * (if k == 0 {
                                0.0
                            } else {
                                120.0 + unit(hk ^ 1) * 90.0
                            });
                    let kind = rock_kind(q, hk);
                    let s = if k == 0 { 1.15 } else { 0.7 } + 0.25 * unit(hk ^ 2);
                    let r = kind.half_footprint().length() * s;
                    if ctx.clear(q, r * 0.8, 80.0, 0.84) {
                        out.push(prop_at(
                            ctx,
                            kind,
                            q,
                            unit(hk ^ 3) * 360.0,
                            s,
                            r * 0.6,
                            10.0 * s,
                            hk,
                        ));
                    }
                }
            }
            FeatureKind::BushClump => {
                for k in 0..4u32 {
                    let hk = hash_u32(h ^ (k + 90).wrapping_mul(0x2545_f491));
                    let q = f.p
                        + along * ((k as f32 - 1.5) * 85.0)
                        + across * ((unit(hk) - 0.5) * 50.0);
                    if ctx.clear(q, 40.0, 60.0, 0.82) {
                        let s = 1.0 + 0.4 * unit(hk ^ 1);
                        out.push(prop_at(
                            ctx,
                            PropKind::BushRound,
                            q,
                            unit(hk ^ 2) * 360.0,
                            s,
                            50.0 * s,
                            6.0 * s,
                            hk,
                        ));
                    }
                }
            }
        }
    }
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
