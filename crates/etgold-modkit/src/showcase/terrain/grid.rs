use glam::{Vec2, Vec3};

use super::super::{
    IRON_VALLEY_HALF_EXTENT as HALF, IRON_VALLEY_TILE_RES, IRON_VALLEY_TILES_PER_AXIS,
};
use crate::noise::{fbm, ridged, smoothstep};

/// Global sample grid side (`4 * 192 + 1`).
pub(in crate::showcase) const GRID_N: usize =
    IRON_VALLEY_TILES_PER_AXIS * (IRON_VALLEY_TILE_RES as usize - 1) + 1;
/// Grid spacing in id units.
pub(in crate::showcase) const CELL: f32 = 2.0 * HALF / (GRID_N - 1) as f32;

/// Row-major scalar field over the global grid.
#[derive(Debug, Clone)]
pub(in crate::showcase) struct Grid {
    pub(in crate::showcase) data: Vec<f32>,
}

impl Grid {
    pub(super) fn filled(v: f32) -> Self {
        Self {
            data: vec![v; GRID_N * GRID_N],
        }
    }

    #[inline]
    pub(in crate::showcase) fn at(&self, ix: usize, iy: usize) -> f32 {
        self.data[iy.min(GRID_N - 1) * GRID_N + ix.min(GRID_N - 1)]
    }

    /// Bilinear sample at world `(x, y)` (clamped to the grid).
    pub(in crate::showcase) fn sample(&self, x: f32, y: f32) -> f32 {
        let fx = ((x + HALF) / CELL).clamp(0.0, (GRID_N - 1) as f32);
        let fy = ((y + HALF) / CELL).clamp(0.0, (GRID_N - 1) as f32);
        let ix = (fx.floor() as usize).min(GRID_N - 2);
        let iy = (fy.floor() as usize).min(GRID_N - 2);
        let tx = fx - ix as f32;
        let ty = fy - iy as f32;
        let a = self.at(ix, iy) + (self.at(ix + 1, iy) - self.at(ix, iy)) * tx;
        let b = self.at(ix, iy + 1) + (self.at(ix + 1, iy + 1) - self.at(ix, iy + 1)) * tx;
        a + (b - a) * ty
    }

    /// Upward unit surface normal at world `(x, y)` from central differences.
    pub(in crate::showcase) fn normal(&self, x: f32, y: f32) -> Vec3 {
        let d = CELL;
        let dx = self.sample(x + d, y) - self.sample(x - d, y);
        let dy = self.sample(x, y + d) - self.sample(x, y - d);
        Vec3::new(-dx, -dy, 2.0 * d).normalize()
    }
}

/// World coordinate of grid column / row `i`.
#[inline]
pub(in crate::showcase) fn grid_coord(i: usize) -> f32 {
    -HALF + i as f32 * CELL
}

/// Oriented 2D box.
#[derive(Debug, Clone, Copy)]
pub(in crate::showcase) struct Obb {
    pub(in crate::showcase) c: Vec2,
    pub(in crate::showcase) u: Vec2,
    pub(in crate::showcase) half: Vec2,
}

impl Obb {
    pub(in crate::showcase) fn new(c: Vec2, half: Vec2, yaw: f32) -> Self {
        Self {
            c,
            u: Vec2::new(yaw.cos(), yaw.sin()),
            half,
        }
    }

    fn v(&self) -> Vec2 {
        self.u.perp()
    }

    pub(in crate::showcase) fn overlaps(&self, o: &Obb, margin: f32) -> bool {
        let d = o.c - self.c;
        for axis in [self.u, self.v(), o.u, o.v()] {
            let r1 = self.half.x * self.u.dot(axis).abs() + self.half.y * self.v().dot(axis).abs();
            let r2 = o.half.x * o.u.dot(axis).abs() + o.half.y * o.v().dot(axis).abs();
            if d.dot(axis).abs() > r1 + r2 + margin {
                return false;
            }
        }
        true
    }

    pub(in crate::showcase) fn contains(&self, p: Vec2, margin: f32) -> bool {
        let d = p - self.c;
        d.dot(self.u).abs() <= self.half.x + margin && d.dot(self.v()).abs() <= self.half.y + margin
    }

    /// Corners, edge midpoints and centre.
    pub(in crate::showcase) fn samples(&self) -> [Vec2; 9] {
        let (u, v) = (self.u * self.half.x, self.v() * self.half.y);
        let c = self.c;
        [
            c,
            c + u,
            c - u,
            c + v,
            c - v,
            c + u + v,
            c + u - v,
            c - u + v,
            c - u - v,
        ]
    }
}

/// Rounded, rotated rectangular flattening pad.
#[derive(Debug, Clone)]
pub(super) struct Pad {
    pub(super) center: Vec2,
    pub(super) half: Vec2,
    pub(super) yaw: f32,
    pub(super) corner: f32,
    pub(super) falloff: f32,
    pub(super) target: f32,
}

impl Pad {
    fn sdf(&self, x: f32, y: f32) -> f32 {
        let (s, c) = self.yaw.sin_cos();
        let d = Vec2::new(x, y) - self.center;
        let local = Vec2::new(d.x * c + d.y * s, -d.x * s + d.y * c).abs();
        let q = local - (self.half - Vec2::splat(self.corner));
        q.max(Vec2::ZERO).length() + q.x.max(q.y).min(0.0) - self.corner
    }

    fn weight(&self, x: f32, y: f32) -> f32 {
        1.0 - smoothstep(0.0, self.falloff, self.sdf(x, y))
    }

    fn reach(&self) -> f32 {
        self.half.length() + self.falloff
    }
}

pub(super) fn for_each_cell_in(
    center: Vec2,
    reach: f32,
    mut f: impl FnMut(usize, usize, f32, f32),
) {
    let lo = |v: f32| (((v - reach + HALF) / CELL).floor().max(0.0) as usize).min(GRID_N - 1);
    let hi = |v: f32| (((v + reach + HALF) / CELL).ceil().max(0.0) as usize).min(GRID_N - 1);
    for iy in lo(center.y)..=hi(center.y) {
        let y = grid_coord(iy);
        for ix in lo(center.x)..=hi(center.x) {
            f(ix, iy, grid_coord(ix), y);
        }
    }
}

pub(super) fn apply_pad(height: &mut Grid, pad_w: &mut Grid, pad: &Pad, protect: Option<&Grid>) {
    for_each_cell_in(pad.center, pad.reach(), |ix, iy, x, y| {
        let mut w = pad.weight(x, y);
        if let Some(core) = protect {
            w *= 1.0 - core.at(ix, iy);
        }
        if w > 0.0 {
            let i = iy * GRID_N + ix;
            height.data[i] += (pad.target - height.data[i]) * w;
            pad_w.data[i] = pad_w.data[i].max(w);
        }
    });
}

pub(super) fn mean_height_in(height: &Grid, center: Vec2, half: Vec2, yaw: f32) -> f32 {
    let obb = Obb::new(center, half, yaw);
    let s = obb.samples();
    s.iter().map(|p| height.sample(p.x, p.y)).sum::<f32>() / s.len() as f32
}

/// Water surface elevation (id Tech 3 Z-up) for the meandering valley river.
pub(in crate::showcase) const RIVER_WATER_Z: f32 = 64.0;
/// Riverbed elevation along the channel centre line.
pub(in crate::showcase) const RIVER_BED_Z: f32 = -44.0;
/// Surrounding valley floodplain elevation beside the riverbanks.
pub(in crate::showcase) const FLOODPLAIN_Z: f32 = 196.0;
/// Elevated plateau height of Axis HQ and Allies HQ overlooking the valley.
pub(in crate::showcase) const HQ_PLATEAU_Z: f32 = 580.0;
/// Absolute world `|y|` where fortified barbed-wire & river-boom barriers seal both river ends.
pub(in crate::showcase) const RIVER_END_Y: f32 = 20_400.0;
/// Absolute world `|y|` where the river water volume terminates inside the gorge dam headwalls.
pub(in crate::showcase) const RIVER_WATER_END_Y: f32 = 21_450.0;
/// Outer half-width of the river channel (bed + banks) used for exclusion tests.
pub(in crate::showcase) const RIVER_CLEARANCE: f32 = 620.0;

/// Walkable pebble beach / off-ramp carved into one bank of the river: `(y_center, side, half_len)`.
pub(in crate::showcase) const RIVER_BEACHES: [(f32, f32, f32); 26] = [
    (-19_000.0, -1.0, 560.0),
    (-18_400.0, 1.0, 560.0),
    (-16_400.0, 1.0, 580.0),
    (-14_200.0, -1.0, 540.0),
    (-14_000.0, 1.0, 540.0),
    (-10_800.0, -1.0, 580.0),
    (-10_400.0, 1.0, 560.0),
    (-8_400.0, 1.0, 600.0),
    (-7_600.0, -1.0, 580.0),
    (-5_400.0, -1.0, 600.0),
    (-4_800.0, 1.0, 580.0),
    (-2_400.0, -1.0, 560.0),
    (-2_100.0, 1.0, 560.0),
    (2_100.0, -1.0, 560.0),
    (2_400.0, 1.0, 560.0),
    (4_800.0, -1.0, 580.0),
    (5_400.0, 1.0, 600.0),
    (7_600.0, 1.0, 580.0),
    (8_400.0, -1.0, 600.0),
    (10_400.0, -1.0, 560.0),
    (10_800.0, 1.0, 580.0),
    (14_000.0, -1.0, 540.0),
    (14_200.0, 1.0, 540.0),
    (16_600.0, -1.0, 580.0),
    (18_400.0, -1.0, 560.0),
    (19_000.0, 1.0, 560.0),
];

/// Meandering river centre line `x(y)` (flows south through the middle of the valley).
pub(in crate::showcase) fn river_x(y: f32) -> f32 {
    1_450.0 * (y / 5_600.0 + 0.25).sin()
        + 420.0 * (y / 2_100.0 + 1.1).sin()
        + 150.0 * (y / 950.0 + 2.0).sin()
        - 600.0
}

#[inline]
pub(in crate::showcase) fn river_bed_half_width(y: f32) -> f32 {
    240.0 + 45.0 * (y / 1_700.0).sin()
}

/// Beach / off-ramp weight in `[0, 1]` at world `(x, y)` on the side of the river containing `x`.
pub(in crate::showcase) fn river_beach_weight(x: f32, y: f32) -> f32 {
    let dx = x - river_x(y);
    let side = if dx >= 0.0 { 1.0 } else { -1.0 };
    let side_blend = smoothstep(0.0, 140.0, dx.abs());
    let mut best = 0.0_f32;
    for &(yc, b_side, half_len) in &RIVER_BEACHES {
        if (b_side - side).abs() > 0.5 {
            continue;
        }
        let dy = (y - yc).abs();
        if dy < half_len {
            let w = 1.0 - smoothstep(half_len * 0.35, half_len, dy);
            best = best.max(w);
        }
    }
    best * side_blend
}

/// River carve weight (`1` on the riverbed floor, smoothly falling to `0` at the top of the bank).
pub(in crate::showcase) fn river_carve_weight(x: f32, y: f32) -> f32 {
    let end_fade = 1.0 - smoothstep(RIVER_END_Y + 600.0, RIVER_WATER_END_Y + 450.0, y.abs());
    if end_fade <= 0.0 {
        return 0.0;
    }
    let dx = x - river_x(y);
    let d = dx.abs();
    let side = if dx >= 0.0 { 1.0 } else { -1.0 };
    let beach = river_beach_weight(x, y);
    let near_bridge = [0.0_f32, 12_500.0, -12_500.0]
        .into_iter()
        .map(|by| 1.0 - smoothstep(420.0, 960.0, (y - by).abs()))
        .fold(0.0_f32, f32::max);
    let organic = (70.0 * (y / 1_350.0 + side * 1.4).sin() + 40.0 * (y / 620.0 - side * 0.8).cos())
        * (1.0 - near_bridge);
    let base_bank = (310.0 + organic).clamp(245.0, 410.0);
    let bed = river_bed_half_width(y) - 40.0 * beach;
    let bank_w = base_bank + (680.0 - base_bank) * beach;
    (1.0 - smoothstep(bed, bed + bank_w, d)) * end_fade
}

/// Depth of the river channel below the surrounding valley floodplain at `(x, y)`.
pub(in crate::showcase) fn channel_depth(x: f32, y: f32) -> f32 {
    (FLOODPLAIN_Z - RIVER_BED_Z) * river_carve_weight(x, y)
}

struct Hill {
    c: Vec2,
    r: f32,
    h: f32,
}

struct Ridge {
    a: Vec2,
    b: Vec2,
    w: f32,
    h: f32,
}

const HILLS: [Hill; 9] = [
    Hill {
        c: Vec2::new(-6_600.0, -18_800.0),
        r: 3_400.0,
        h: 620.0,
    },
    Hill {
        c: Vec2::new(-14_200.0, 11_600.0),
        r: 3_100.0,
        h: 640.0,
    },
    Hill {
        c: Vec2::new(14_200.0, -11_600.0),
        r: 3_100.0,
        h: 640.0,
    },
    Hill {
        c: Vec2::new(-6_400.0, -5_600.0),
        r: 2_300.0,
        h: 280.0,
    },
    Hill {
        c: Vec2::new(6_400.0, 5_600.0),
        r: 2_300.0,
        h: 280.0,
    },
    Hill {
        c: Vec2::new(-15_600.0, -13_800.0),
        r: 2_800.0,
        h: 420.0,
    },
    Hill {
        c: Vec2::new(15_600.0, 13_800.0),
        r: 2_800.0,
        h: 420.0,
    },
    Hill {
        c: Vec2::new(9_200.0, 18_800.0),
        r: 3_200.0,
        h: 560.0,
    },
    Hill {
        c: Vec2::new(7_800.0, -18_600.0),
        r: 3_000.0,
        h: 520.0,
    },
];

const RIDGES: [Ridge; 6] = [
    Ridge {
        a: Vec2::new(-15_200.0, 3_600.0),
        b: Vec2::new(-8_800.0, 2_800.0),
        w: 1_350.0,
        h: 420.0,
    },
    Ridge {
        a: Vec2::new(-15_200.0, -3_600.0),
        b: Vec2::new(-8_800.0, -2_800.0),
        w: 1_350.0,
        h: 420.0,
    },
    Ridge {
        a: Vec2::new(15_200.0, -3_600.0),
        b: Vec2::new(8_800.0, -2_800.0),
        w: 1_350.0,
        h: 420.0,
    },
    Ridge {
        a: Vec2::new(15_200.0, 3_600.0),
        b: Vec2::new(8_800.0, 2_800.0),
        w: 1_350.0,
        h: 420.0,
    },
    Ridge {
        a: Vec2::new(-9_600.0, 16_200.0),
        b: Vec2::new(-4_000.0, 20_800.0),
        w: 1_750.0,
        h: 720.0,
    },
    Ridge {
        a: Vec2::new(9_600.0, -16_200.0),
        b: Vec2::new(4_000.0, -20_800.0),
        w: 1_750.0,
        h: 720.0,
    },
];

pub(super) const RADAR_HILL_CENTER: Vec2 = Vec2::new(2_800.0, 15_400.0);

#[inline]
fn bump(t: f32) -> f32 {
    if t >= 1.0 {
        0.0
    } else {
        let s = 1.0 - t * t;
        s * s
    }
}

pub(super) fn seg_dist(p: Vec2, a: Vec2, b: Vec2) -> (f32, f32) {
    let ab = b - a;
    let len2 = ab.length_squared().max(1e-6);
    let t = ((p - a).dot(ab) / len2).clamp(0.0, 1.0);
    ((p - (a + ab * t)).length(), t)
}

/// Natural (pre-earthworks) terrain height without the river channel.
pub(in crate::showcase) fn natural_height(x: f32, y: f32) -> f32 {
    let wx = x + 1_300.0 * fbm(x / 9_000.0, y / 9_000.0, 3, 0.5, 11);
    let wy = y + 1_300.0 * fbm(x / 9_000.0 + 17.3, y / 9_000.0 - 8.1, 3, 0.5, 12);
    let macro_n = fbm(wx / 12_000.0, wy / 12_000.0, 4, 0.5, 13);
    let rolling = fbm(wx / 2_800.0, wy / 2_800.0, 4, 0.5, 14);
    let detail = fbm(x / 560.0, y / 560.0, 2, 0.5, 15);
    let d_r = (x - river_x(y)).abs();
    let bank_flat = smoothstep(540.0, 2_200.0, d_r);
    let valley = smoothstep(1_100.0, 8_200.0, d_r);
    let mut h = FLOODPLAIN_Z
        + valley * 200.0
        + (macro_n * 380.0 + rolling * 115.0) * (0.12 + 0.88 * bank_flat)
        + detail * 10.0 * bank_flat;
    let p = Vec2::new(x, y);
    for hill in &HILLS {
        let d = (p - hill.c).length();
        if d < hill.r {
            let crag = 0.84 + 0.16 * ridged(x / 1_400.0, y / 1_400.0, 3, 27);
            h += hill.h * bump(d / hill.r) * crag * bank_flat;
        }
    }
    let d_radar = (p - RADAR_HILL_CENTER).length();
    if d_radar < 3_400.0 {
        let profile = 1.0 - smoothstep(860.0, 3_050.0, d_radar);
        let flank =
            smoothstep(780.0, 1_350.0, d_radar) * (1.0 - smoothstep(2_200.0, 3_300.0, d_radar));
        let crag = ridged(x / 1_100.0, y / 1_100.0, 4, 29);
        let river_guard = smoothstep(520.0, 1_100.0, d_r);
        h += (790.0 * profile + 135.0 * flank * crag) * river_guard;
    }
    for ridge in &RIDGES {
        let (d, _) = seg_dist(p, ridge.a, ridge.b);
        if d < ridge.w {
            let crest = 0.72 + 0.28 * ridged(x / 2_200.0, y / 2_200.0, 4, 21);
            h += ridge.h * bump(d / ridge.w) * crest * bank_flat;
        }
    }
    let (ax, ay) = (x.abs() / HALF, y.abs() / HALF);
    let r = (ax.powi(8) + ay.powi(8)).powf(0.125) * HALF;
    let e_w = (HALF - r) + 1_500.0 * fbm(x / 4_800.0, y / 4_800.0, 4, 0.5, 16);
    let m = smoothstep(5_400.0, 400.0, e_w);
    if m > 0.0 {
        let river_gorge = if y.abs() > 17_500.0 {
            let pass = smoothstep(700.0, 4_200.0, d_r);
            let end_close = smoothstep(RIVER_END_Y + 150.0, RIVER_WATER_END_Y + 950.0, y.abs());
            pass.max(end_close)
        } else {
            1.0
        };
        h += m.powf(1.35)
            * river_gorge
            * (1_450.0
                + 1_050.0 * ridged(x / 4_800.0, y / 4_800.0, 5, 17)
                + 420.0 * ridged(x / 1_600.0, y / 1_600.0, 3, 18));
    }
    h
}

struct Gully {
    a: Vec2,
    b: Vec2,
    width: f32,
    depth: f32,
    phase: f32,
}

const GULLIES: [Gully; 6] = [
    Gully {
        a: Vec2::new(-12_200.0, 3_800.0),
        b: Vec2::new(-2_200.0, 2_600.0),
        width: 280.0,
        depth: 58.0,
        phase: 0.4,
    },
    Gully {
        a: Vec2::new(-9_600.0, -4_200.0),
        b: Vec2::new(-2_000.0, -2_800.0),
        width: 270.0,
        depth: 54.0,
        phase: 1.9,
    },
    Gully {
        a: Vec2::new(12_200.0, -3_800.0),
        b: Vec2::new(2_600.0, -2_500.0),
        width: 280.0,
        depth: 58.0,
        phase: 3.1,
    },
    Gully {
        a: Vec2::new(9_600.0, 4_200.0),
        b: Vec2::new(2_200.0, 3_000.0),
        width: 270.0,
        depth: 54.0,
        phase: 4.5,
    },
    Gully {
        a: Vec2::new(4_800.0, 11_400.0),
        b: Vec2::new(600.0, 9_600.0),
        width: 250.0,
        depth: 48.0,
        phase: 2.4,
    },
    Gully {
        a: Vec2::new(-6_200.0, -13_800.0),
        b: Vec2::new(-1_200.0, -11_200.0),
        width: 260.0,
        depth: 50.0,
        phase: 5.2,
    },
];

/// Normalized `[0, 1]` drainage swale weight at world `(x, y)` (before road/pad masking).
pub(in crate::showcase) fn gully_weight(x: f32, y: f32) -> f32 {
    let p = Vec2::new(x, y);
    let mut best = 0.0_f32;
    for g in &GULLIES {
        let ab = g.b - g.a;
        let len = ab.length().max(1.0);
        let dir = ab / len;
        let perp = dir.perp();
        let rel = p - g.a;
        let s = rel.dot(dir);
        if !(-g.width..=len + g.width).contains(&s) {
            continue;
        }
        let t = (s / len).clamp(0.0, 1.0);
        let end_fade = smoothstep(0.0, 0.14, t) * (1.0 - smoothstep(0.86, 1.0, t));
        let meander = 240.0 * (t * std::f32::consts::TAU * 1.5 + g.phase).sin();
        let lat = (rel.dot(perp) - meander).abs();
        let profile = 1.0 - smoothstep(g.width * 0.25, g.width, lat);
        best = best.max(profile * end_fade * (g.depth / 58.0));
    }
    best
}
