//! Iron Valley terrain synthesis: a deterministic organic height grid (domain-warped fBm,
//! ridged multifractal ridges, designed hills, perimeter mountains, a meandering river channel)
//! with flattened HQ / village / objective pads, graded vehicle roads with bridges, and building
//! plots placed along the roads.
//!
//! Everything is computed once on the global `769 × 769` sample grid (`64`-unit spacing) that
//! the `4 × 4` heightfield tiles are cut from, so tile borders are seamless by construction and
//! every placement query samples exactly the terrain the client and server collide with.

use glam::{Vec2, Vec3};

use super::props::PropKind;
use super::{
    IRON_VALLEY_HALF_EXTENT as HALF, IRON_VALLEY_MAX_Z, IRON_VALLEY_MIN_Z, IRON_VALLEY_TILE_RES,
    IRON_VALLEY_TILES_PER_AXIS,
};
use crate::noise::{SplitMix64, fbm, ridged, smoothstep};

/// Global sample grid side (`4 * 192 + 1`).
pub(super) const GRID_N: usize =
    IRON_VALLEY_TILES_PER_AXIS * (IRON_VALLEY_TILE_RES as usize - 1) + 1;
/// Grid spacing in id units.
pub(super) const CELL: f32 = 2.0 * HALF / (GRID_N - 1) as f32;
/// Arc-length spacing of sampled road centre lines.
const ROAD_STEP: f32 = 64.0;
/// Maximum road grade (rise / run): normal.z >= 0.989 along every road.
const MAX_GRADE: f32 = 0.15;
/// Width of the blend from road surface back to natural terrain.
const ROAD_SHOULDER: f32 = 420.0;

/// Row-major scalar field over the global grid.
#[derive(Debug, Clone)]
pub(super) struct Grid {
    pub(super) data: Vec<f32>,
}

impl Grid {
    fn filled(v: f32) -> Self {
        Self {
            data: vec![v; GRID_N * GRID_N],
        }
    }

    #[inline]
    pub(super) fn at(&self, ix: usize, iy: usize) -> f32 {
        self.data[iy.min(GRID_N - 1) * GRID_N + ix.min(GRID_N - 1)]
    }

    /// Bilinear sample at world `(x, y)` (clamped to the grid).
    pub(super) fn sample(&self, x: f32, y: f32) -> f32 {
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
    pub(super) fn normal(&self, x: f32, y: f32) -> Vec3 {
        let d = CELL;
        let dx = self.sample(x + d, y) - self.sample(x - d, y);
        let dy = self.sample(x, y + d) - self.sample(x, y - d);
        Vec3::new(-dx, -dy, 2.0 * d).normalize()
    }
}

/// World coordinate of grid column / row `i`.
#[inline]
pub(super) fn grid_coord(i: usize) -> f32 {
    -HALF + i as f32 * CELL
}

/// Water surface elevation (id Tech 3 Z-up) for the meandering valley river.
pub(super) const RIVER_WATER_Z: f32 = 64.0;
/// Riverbed elevation along the channel centre line.
pub(super) const RIVER_BED_Z: f32 = -44.0;
/// Surrounding valley floodplain elevation beside the riverbanks.
pub(super) const FLOODPLAIN_Z: f32 = 196.0;
/// Elevated plateau height of Axis HQ and Allies HQ overlooking the valley.
pub(super) const HQ_PLATEAU_Z: f32 = 580.0;
/// Absolute world `|y|` where fortified barbed-wire & river-boom barriers seal both river ends.
pub(super) const RIVER_END_Y: f32 = 20_400.0;
/// Absolute world `|y|` where the river water volume terminates inside the gorge dam headwalls.
pub(super) const RIVER_WATER_END_Y: f32 = 21_450.0;

/// Walkable pebble beach / off-ramp carved into one bank of the river: `(y_center, side, half_len)`
/// where `side` is `-1.0` (west bank) or `+1.0` (east bank). Spaced regularly along the entire
/// playable river (clear of the three bridge crossings at `y = 0, ±12_500`, Millford, and Rail Depot)
/// so swimmers can always walk back onto land within a few seconds.
pub(super) const RIVER_BEACHES: [(f32, f32, f32); 26] = [
    // South approach near the south river blockade
    (-19_000.0, -1.0, 560.0),
    (-18_400.0, 1.0, 560.0),
    // South sector (east bank opposite Rail Depot, plus flanking South Bridge)
    (-16_400.0, 1.0, 580.0),
    (-14_200.0, -1.0, 540.0),
    (-14_000.0, 1.0, 540.0),
    // South-central valley (between South Bridge and Millford)
    (-10_800.0, -1.0, 580.0),
    (-10_400.0, 1.0, 560.0),
    (-8_400.0, 1.0, 600.0),
    (-7_600.0, -1.0, 580.0),
    (-5_400.0, -1.0, 600.0),
    (-4_800.0, 1.0, 580.0),
    (-2_400.0, -1.0, 560.0),
    (-2_100.0, 1.0, 560.0),
    // North-central valley (between Millford and North Bridge)
    (2_100.0, -1.0, 560.0),
    (2_400.0, 1.0, 560.0),
    (4_800.0, -1.0, 580.0),
    (5_400.0, 1.0, 600.0),
    (7_600.0, 1.0, 580.0),
    (8_400.0, -1.0, 600.0),
    (10_400.0, -1.0, 560.0),
    (10_800.0, 1.0, 580.0),
    // North sector (flanking North Bridge & north approach to north river blockade)
    (14_000.0, -1.0, 540.0),
    (14_200.0, 1.0, 540.0),
    (16_600.0, -1.0, 580.0),
    (18_400.0, -1.0, 560.0),
    (19_000.0, 1.0, 560.0),
];

/// Meandering river centre line `x(y)` (flows south through the middle of the valley).
pub(super) fn river_x(y: f32) -> f32 {
    1_450.0 * (y / 5_600.0 + 0.25).sin()
        + 420.0 * (y / 2_100.0 + 1.1).sin()
        + 150.0 * (y / 950.0 + 2.0).sin()
        - 600.0
}

/// Half-width of the flat riverbed floor at world `y`.
#[inline]
pub(super) fn river_bed_half_width(y: f32) -> f32 {
    240.0 + 45.0 * (y / 1_700.0).sin()
}

/// Beach / off-ramp weight in `[0, 1]` at world `(x, y)` on the side of the river containing `x`.
pub(super) fn river_beach_weight(x: f32, y: f32) -> f32 {
    let dx = x - river_x(y);
    let side = if dx >= 0.0 { 1.0 } else { -1.0 };
    // Smoothly damp across the centre line so opposite banks blend seamlessly in the deep channel.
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
///
/// Banks vary organically in width (breaking up the canal/trench silhouette), widen smoothly into
/// gentle walkable pebble beaches (`normal.z >= 0.88`) at every [`RIVER_BEACHES`] off-ramp, keep
/// crisp bridge spans at `y = 0, ±12_500`, and terminate cleanly inside the closing mountain walls
/// beyond [`RIVER_WATER_END_Y`].
pub(super) fn river_carve_weight(x: f32, y: f32) -> f32 {
    let end_fade = 1.0 - smoothstep(RIVER_END_Y + 600.0, RIVER_WATER_END_Y + 450.0, y.abs());
    if end_fade <= 0.0 {
        return 0.0;
    }
    let dx = x - river_x(y);
    let d = dx.abs();
    let side = if dx >= 0.0 { 1.0 } else { -1.0 };
    let beach = river_beach_weight(x, y);
    // Keep bridge abutments tight and uniform at the three crossings (`y = 0, ±12_500`).
    let near_bridge = [0.0_f32, 12_500.0, -12_500.0]
        .into_iter()
        .map(|by| 1.0 - smoothstep(420.0, 960.0, (y - by).abs()))
        .fold(0.0_f32, f32::max);
    let organic = (70.0 * (y / 1_350.0 + side * 1.4).sin()
        + 40.0 * (y / 620.0 - side * 0.8).cos())
        * (1.0 - near_bridge);
    let base_bank = (310.0 + organic).clamp(245.0, 410.0);
    // Beaches pull the inner shelf slightly closer and widen the outer ramp to 680u (`normal.z >= 0.88`).
    let bed = river_bed_half_width(y) - 40.0 * beach;
    let bank_w = base_bank + (680.0 - base_bank) * beach;
    (1.0 - smoothstep(bed, bed + bank_w, d)) * end_fade
}

/// Depth of the river channel below the surrounding valley floodplain at `(x, y)`.
pub(super) fn channel_depth(x: f32, y: f32) -> f32 {
    (FLOODPLAIN_Z - RIVER_BED_Z) * river_carve_weight(x, y)
}

/// Outer half-width of the river channel (bed + banks) used for exclusion tests.
pub(super) const RIVER_CLEARANCE: f32 = 620.0;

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
    // Hill 214 rising directly behind Rail Depot (concept art 04, 07).
    Hill {
        c: Vec2::new(-6_600.0, -18_800.0),
        r: 3_400.0,
        h: 620.0,
    },
    // Craggy bluff behind Westbrook Village (concept art 08).
    Hill {
        c: Vec2::new(-14_200.0, 11_600.0),
        r: 3_100.0,
        h: 640.0,
    },
    // Mirror rocky bluff behind Eastvale Village (concept art 04).
    Hill {
        c: Vec2::new(14_200.0, -11_600.0),
        r: 3_100.0,
        h: 640.0,
    },
    // Mid-valley flanking hills framing Millford approaches.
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
    // Outer flank hills behind Kesselfeld and Hollow Farm.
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
    // Northern flank massif east of Radar Hill.
    Hill {
        c: Vec2::new(9_200.0, 18_800.0),
        r: 3_200.0,
        h: 560.0,
    },
    // Southern flank hill south-east of Eastvale.
    Hill {
        c: Vec2::new(7_800.0, -18_600.0),
        r: 3_000.0,
        h: 520.0,
    },
];

const RIDGES: [Ridge; 6] = [
    // "Iron Valley" highway corridor ridges flanking both HQ approaches.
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
    // Long north-west and south-east Alpine spurs.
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

/// Radar Hill craggy summit centre (east of the northern river bend, concept art 01, 03, 06).
const RADAR_HILL_CENTER: Vec2 = Vec2::new(2_800.0, 15_400.0);

#[inline]
fn bump(t: f32) -> f32 {
    if t >= 1.0 {
        0.0
    } else {
        let s = 1.0 - t * t;
        s * s
    }
}

/// Distance from `p` to segment `a..b` and the segment parameter.
fn seg_dist(p: Vec2, a: Vec2, b: Vec2) -> (f32, f32) {
    let ab = b - a;
    let len2 = ab.length_squared().max(1e-6);
    let t = ((p - a).dot(ab) / len2).clamp(0.0, 1.0);
    ((p - (a + ab * t)).length(), t)
}

/// Natural (pre-earthworks) terrain height without the river channel.
pub(super) fn natural_height(x: f32, y: f32) -> f32 {
    let wx = x + 1_300.0 * fbm(x / 9_000.0, y / 9_000.0, 3, 0.5, 11);
    let wy = y + 1_300.0 * fbm(x / 9_000.0 + 17.3, y / 9_000.0 - 8.1, 3, 0.5, 12);
    let macro_n = fbm(wx / 12_000.0, wy / 12_000.0, 4, 0.5, 13);
    let rolling = fbm(wx / 2_800.0, wy / 2_800.0, 4, 0.5, 14);
    let detail = fbm(x / 560.0, y / 560.0, 2, 0.5, 15);
    let d_r = (x - river_x(y)).abs();
    // Valley floor stays near FLOODPLAIN_Z beside the riverbanks so the water plane is
    // consistent along the full valley, rising gently into rolling foothills outward.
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
    // Radar Hill: steep craggy bastion towering over the northern river bend (concept art 03, 06).
    let d_radar = (p - RADAR_HILL_CENTER).length();
    if d_radar < 3_400.0 {
        // Flat mesa top inside r=880, steep craggy cliff skirt out to r=3100.
        let profile = 1.0 - smoothstep(860.0, 3_050.0, d_radar);
        let flank =
            smoothstep(780.0, 1_350.0, d_radar) * (1.0 - smoothstep(2_200.0, 3_300.0, d_radar));
        let crag = ridged(x / 1_100.0, y / 1_100.0, 4, 29);
        // Keep the river corridor carved cleanly even where the western cliff reaches the bank.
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
    // Perimeter Alpine mountain rim enclosing the valley, with a scenic gorge where the river
    // enters from the north and exits to the south (concept art 01..05).
    let (ax, ay) = (x.abs() / HALF, y.abs() / HALF);
    let r = (ax.powi(8) + ay.powi(8)).powf(0.125) * HALF;
    let e_w = (HALF - r) + 1_500.0 * fbm(x / 4_800.0, y / 4_800.0, 4, 0.5, 16);
    let m = smoothstep(5_400.0, 400.0, e_w);
    if m > 0.0 {
        // Carve a scenic flanking canyon along the river approaches up to `RIVER_END_Y`, then
        // close the Alpine mountain rim completely across both ends so players never see or swim
        // into the map edge abyss.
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

/// Rounded, rotated rectangular flattening pad.
#[derive(Debug, Clone)]
pub(super) struct Pad {
    pub(super) center: Vec2,
    pub(super) half: Vec2,
    /// Rotation in radians (local X axis direction).
    pub(super) yaw: f32,
    pub(super) corner: f32,
    pub(super) falloff: f32,
    pub(super) target: f32,
}

impl Pad {
    /// Signed distance outside the pad core (negative inside).
    pub(super) fn sdf(&self, x: f32, y: f32) -> f32 {
        let (s, c) = self.yaw.sin_cos();
        let d = Vec2::new(x, y) - self.center;
        let local = Vec2::new(d.x * c + d.y * s, -d.x * s + d.y * c).abs();
        let q = local - (self.half - Vec2::splat(self.corner));
        q.max(Vec2::ZERO).length() + q.x.max(q.y).min(0.0) - self.corner
    }

    /// Flattening weight (`1` in the core, smooth falloff to `0`).
    pub(super) fn weight(&self, x: f32, y: f32) -> f32 {
        1.0 - smoothstep(0.0, self.falloff, self.sdf(x, y))
    }

    fn reach(&self) -> f32 {
        self.half.length() + self.falloff
    }
}

/// Kind of named site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SiteKind {
    AxisHq,
    AlliesHq,
    Village,
    Farm,
    Town,
    Hill,
    Depot,
}

/// Named map location with a flattened pad.
#[derive(Debug, Clone)]
pub(super) struct Site {
    pub(super) id: &'static str,
    pub(super) kind: SiteKind,
    pub(super) center: Vec2,
    pub(super) half: Vec2,
    pub(super) falloff: f32,
}

/// HQ plateau centre X (Axis west, Allies east).
pub(super) const HQ_X: f32 = 19_456.0;

pub(super) fn sites() -> Vec<Site> {
    let site = |id, kind, center: Vec2, half: Vec2, falloff| Site {
        id,
        kind,
        center,
        half,
        falloff,
    };
    vec![
        site(
            "axis_hq",
            SiteKind::AxisHq,
            Vec2::new(-HQ_X, 0.0),
            Vec2::new(1_700.0, 2_900.0),
            850.0,
        ),
        site(
            "allies_hq",
            SiteKind::AlliesHq,
            Vec2::new(HQ_X, 0.0),
            Vec2::new(1_700.0, 2_900.0),
            850.0,
        ),
        site(
            "westbrook",
            SiteKind::Village,
            Vec2::new(-11_200.0, 8_600.0),
            Vec2::new(680.0, 560.0),
            720.0,
        ),
        site(
            "kesselfeld",
            SiteKind::Farm,
            Vec2::new(-11_400.0, -8_400.0),
            Vec2::new(600.0, 500.0),
            700.0,
        ),
        site(
            "millford_w",
            SiteKind::Town,
            Vec2::new(river_x(200.0) - 1_280.0, 200.0),
            Vec2::new(620.0, 500.0),
            620.0,
        ),
        site(
            "millford_e",
            SiteKind::Town,
            Vec2::new(river_x(-200.0) + 1_280.0, -200.0),
            Vec2::new(600.0, 480.0),
            620.0,
        ),
        site(
            "hollow_farm",
            SiteKind::Farm,
            Vec2::new(11_400.0, 8_400.0),
            Vec2::new(600.0, 500.0),
            700.0,
        ),
        site(
            "eastvale",
            SiteKind::Village,
            Vec2::new(11_200.0, -8_600.0),
            Vec2::new(680.0, 560.0),
            720.0,
        ),
        site(
            "radar_hill",
            SiteKind::Hill,
            RADAR_HILL_CENTER,
            Vec2::new(820.0, 820.0),
            720.0,
        ),
        site(
            "rail_depot",
            SiteKind::Depot,
            Vec2::new(-4_000.0, -15_400.0),
            Vec2::new(1_550.0, 1_100.0),
            850.0,
        ),
    ]
}

pub(super) fn site(id: &str) -> Site {
    sites()
        .into_iter()
        .find(|s| s.id == id)
        .unwrap_or_else(|| sites().remove(0))
}

/// Road control polylines: `(name, half_width, control points)`.
fn road_specs() -> Vec<(&'static str, f32, Vec<Vec2>)> {
    let c = |id: &str| site(id).center;
    let v = Vec2::new;
    let north_x = river_x(12_500.0);
    let south_x = river_x(-12_500.0);
    vec![
        (
            "highway",
            224.0,
            vec![
                v(-HQ_X - 900.0, 0.0),
                v(-17_000.0, 150.0),
                v(-13_200.0, -450.0),
                v(-8_800.0, -300.0),
                v(-4_800.0, 220.0),
                c("millford_w"),
                v(river_x(80.0) - 660.0, 80.0),
                v(river_x(-80.0) + 660.0, -80.0),
                c("millford_e"),
                v(5_000.0, -220.0),
                v(8_800.0, 300.0),
                v(13_200.0, 450.0),
                v(17_000.0, -150.0),
                v(HQ_X + 900.0, 0.0),
            ],
        ),
        (
            "north_road",
            176.0,
            vec![
                v(-18_700.0, 2_200.0),
                v(-16_800.0, 4_600.0),
                v(-14_000.0, 6_800.0),
                c("westbrook"),
                v(-7_800.0, 10_600.0),
                v(-4_200.0, 12_100.0),
                v(north_x - 860.0, 12_460.0),
                v(north_x + 860.0, 12_540.0),
                v(5_600.0, 12_200.0),
                v(8_600.0, 10_400.0),
                c("hollow_farm"),
                v(14_200.0, 6_600.0),
                v(16_800.0, 4_500.0),
                v(18_700.0, 2_200.0),
            ],
        ),
        (
            "south_road",
            176.0,
            vec![
                v(-18_700.0, -2_200.0),
                v(-16_800.0, -4_500.0),
                v(-14_200.0, -6_600.0),
                c("kesselfeld"),
                v(-8_600.0, -10_400.0),
                v(-5_400.0, -12_200.0),
                v(south_x - 860.0, -12_540.0),
                v(south_x + 860.0, -12_460.0),
                v(4_200.0, -12_100.0),
                v(7_800.0, -10_600.0),
                c("eastvale"),
                v(14_000.0, -6_800.0),
                v(16_800.0, -4_600.0),
                v(18_700.0, -2_200.0),
            ],
        ),
        (
            "westbrook_lane",
            160.0,
            vec![
                c("westbrook"),
                v(-8_800.0, 6_200.0),
                v(-6_600.0, 3_600.0),
                v(-5_400.0, 1_600.0),
                v(-4_800.0, 220.0),
            ],
        ),
        (
            "kesselfeld_lane",
            160.0,
            vec![
                c("kesselfeld"),
                v(-9_000.0, -6_000.0),
                v(-6_800.0, -3_200.0),
                v(-5_500.0, -1_100.0),
                v(-4_800.0, 220.0),
            ],
        ),
        (
            "hollow_lane",
            160.0,
            vec![
                c("hollow_farm"),
                v(9_000.0, 6_000.0),
                v(6_800.0, 3_200.0),
                v(5_600.0, 1_100.0),
                v(5_000.0, -220.0),
            ],
        ),
        (
            "eastvale_lane",
            160.0,
            vec![
                c("eastvale"),
                v(8_800.0, -6_200.0),
                v(6_600.0, -3_600.0),
                v(5_500.0, -1_600.0),
                v(5_000.0, -220.0),
            ],
        ),
        (
            // Winding mountain track climbing Radar Hill's rocky southern/eastern flank
            // (concept art 03, 06), arriving at the summit compound gate (grade <= 15%).
            "radar_track",
            144.0,
            vec![
                v(3_400.0, 12_450.0),
                v(4_900.0, 13_100.0),
                v(5_250.0, 14_900.0),
                v(4_450.0, 16_500.0),
                v(3_350.0, 16_350.0),
                RADAR_HILL_CENTER + v(240.0, 620.0),
            ],
        ),
        (
            "depot_track",
            168.0,
            vec![
                v(-4_500.0, -12_350.0),
                v(-4_650.0, -13_700.0),
                c("rail_depot"),
            ],
        ),
    ]
}

/// Sampled, graded road.
#[derive(Debug, Clone)]
pub(super) struct Road {
    pub(super) name: &'static str,
    pub(super) half_width: f32,
    pub(super) points: Vec<Vec2>,
    pub(super) heights: Vec<f32>,
}

impl Road {
    /// Unit tangent at sample `i`.
    pub(super) fn tangent(&self, i: usize) -> Vec2 {
        let n = self.points.len();
        let a = self.points[i.saturating_sub(1)];
        let b = self.points[(i + 1).min(n - 1)];
        (b - a).try_normalize().unwrap_or(Vec2::X)
    }

    /// Index of the sample closest to `p`.
    pub(super) fn closest(&self, p: Vec2) -> usize {
        self.points
            .iter()
            .enumerate()
            .min_by(|a, b| {
                (*a.1 - p)
                    .length_squared()
                    .total_cmp(&(*b.1 - p).length_squared())
            })
            .map_or(0, |(i, _)| i)
    }
}

/// Concrete bridge over the river channel (deck, parapets, pier as world brushes).
#[derive(Debug, Clone)]
pub(super) struct Bridge {
    pub(super) a: Vec2,
    pub(super) b: Vec2,
    pub(super) deck_top: f32,
    pub(super) half_width: f32,
    pub(super) pier: Vec2,
    pub(super) bed_z: f32,
}

/// Placed building / structure.
#[derive(Debug, Clone)]
pub(super) struct Plot {
    pub(super) kind: PropKind,
    pub(super) center: Vec2,
    /// Yaw in degrees (local `-Y` front faces `(sin, -cos)`).
    pub(super) yaw_deg: f32,
    pub(super) z: f32,
    pub(super) cluster: u32,
}

impl Plot {
    pub(super) fn obb(&self) -> Obb {
        Obb::new(
            self.center,
            self.kind.half_footprint(),
            self.yaw_deg.to_radians(),
        )
    }
}

/// Oriented 2D box.
#[derive(Debug, Clone, Copy)]
pub(super) struct Obb {
    pub(super) c: Vec2,
    pub(super) u: Vec2,
    pub(super) half: Vec2,
}

impl Obb {
    pub(super) fn new(c: Vec2, half: Vec2, yaw: f32) -> Self {
        Self {
            c,
            u: Vec2::new(yaw.cos(), yaw.sin()),
            half,
        }
    }

    fn v(&self) -> Vec2 {
        self.u.perp()
    }

    pub(super) fn overlaps(&self, o: &Obb, margin: f32) -> bool {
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

    pub(super) fn contains(&self, p: Vec2, margin: f32) -> bool {
        let d = p - self.c;
        d.dot(self.u).abs() <= self.half.x + margin && d.dot(self.v()).abs() <= self.half.y + margin
    }

    /// Corners, edge midpoints and centre.
    pub(super) fn samples(&self) -> [Vec2; 9] {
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

/// Decorative farm field (splat only).
#[derive(Debug, Clone)]
pub(super) struct Field {
    pub(super) obb: Obb,
    pub(super) plowed: bool,
}

/// Artillery shell crater carved into contested open ground.
#[derive(Debug, Clone, Copy)]
pub(super) struct Crater {
    pub(super) center: Vec2,
    pub(super) radius: f32,
    pub(super) depth: f32,
}

/// Winding tributary drainage swales providing cross-country infantry defilade toward the river.
struct Gully {
    a: Vec2,
    b: Vec2,
    width: f32,
    depth: f32,
    phase: f32,
}

const GULLIES: [Gully; 6] = [
    // West-central valley swale draining east toward Millford river bend
    Gully {
        a: Vec2::new(-12_200.0, 3_800.0),
        b: Vec2::new(-2_200.0, 2_600.0),
        width: 280.0,
        depth: 58.0,
        phase: 0.4,
    },
    // South-west flank gully between Kesselfeld and river
    Gully {
        a: Vec2::new(-9_600.0, -4_200.0),
        b: Vec2::new(-2_000.0, -2_800.0),
        width: 270.0,
        depth: 54.0,
        phase: 1.9,
    },
    // East-central valley swale draining west toward Millford
    Gully {
        a: Vec2::new(12_200.0, -3_800.0),
        b: Vec2::new(2_600.0, -2_500.0),
        width: 280.0,
        depth: 58.0,
        phase: 3.1,
    },
    // North-east flank gully between Hollow Farm and Radar Hill
    Gully {
        a: Vec2::new(9_600.0, 4_200.0),
        b: Vec2::new(2_200.0, 3_000.0),
        width: 270.0,
        depth: 54.0,
        phase: 4.5,
    },
    // Radar Hill southern draw
    Gully {
        a: Vec2::new(4_800.0, 11_400.0),
        b: Vec2::new(600.0, 9_600.0),
        width: 250.0,
        depth: 48.0,
        phase: 2.4,
    },
    // Hill 214 northern draw above Rail Depot
    Gully {
        a: Vec2::new(-6_200.0, -13_800.0),
        b: Vec2::new(-1_200.0, -11_200.0),
        width: 260.0,
        depth: 50.0,
        phase: 5.2,
    },
];

/// Normalized `[0, 1]` drainage swale weight at world `(x, y)` (before road/pad masking).
pub(super) fn gully_weight(x: f32, y: f32) -> f32 {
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

/// Fully synthesised Iron Valley terrain and layout.
pub(super) struct Terrain {
    pub(super) height: Grid,
    /// Road surface influence (`1` on the carriageway, fading over the shoulder).
    pub(super) road: Grid,
    /// Gravel carriageway weight.
    pub(super) road_core: Grid,
    /// Clearance from the nearest road edge (distance to centre line minus half width).
    pub(super) road_clear: Grid,
    /// Flattened pad weight (HQ, squares, plots).
    pub(super) pad: Grid,
    pub(super) roads: Vec<Road>,
    pub(super) bridges: Vec<Bridge>,
    pub(super) plots: Vec<Plot>,
    pub(super) obstacles: Vec<Obb>,
    pub(super) fields: Vec<Field>,
    pub(super) craters: Vec<Crater>,
}

fn for_each_cell_in(center: Vec2, reach: f32, mut f: impl FnMut(usize, usize, f32, f32)) {
    let lo = |v: f32| (((v - reach + HALF) / CELL).floor().max(0.0) as usize).min(GRID_N - 1);
    let hi = |v: f32| (((v + reach + HALF) / CELL).ceil().max(0.0) as usize).min(GRID_N - 1);
    for iy in lo(center.y)..=hi(center.y) {
        let y = grid_coord(iy);
        for ix in lo(center.x)..=hi(center.x) {
            f(ix, iy, grid_coord(ix), y);
        }
    }
}

fn apply_pad(height: &mut Grid, pad_w: &mut Grid, pad: &Pad, protect: Option<&Grid>) {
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

fn mean_height_in(height: &Grid, center: Vec2, half: Vec2, yaw: f32) -> f32 {
    let obb = Obb::new(center, half, yaw);
    let s = obb.samples();
    s.iter().map(|p| height.sample(p.x, p.y)).sum::<f32>() / s.len() as f32
}

fn catmull_rom(pts: &[Vec2], step: f32) -> Vec<Vec2> {
    let n = pts.len();
    if n < 2 {
        return pts.to_vec();
    }
    let mut dense = Vec::new();
    for i in 0..n - 1 {
        let p0 = pts[i.saturating_sub(1)];
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = pts[(i + 2).min(n - 1)];
        let sub = (((p2 - p1).length() / 16.0).ceil() as usize).clamp(4, 512);
        for k in 0..sub {
            let t = k as f32 / sub as f32;
            let t2 = t * t;
            let t3 = t2 * t;
            dense.push(
                0.5 * ((2.0 * p1)
                    + (-p0 + p2) * t
                    + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
                    + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3),
            );
        }
    }
    dense.push(pts[n - 1]);
    let mut out = vec![dense[0]];
    let mut carry = 0.0;
    for w in dense.windows(2) {
        let seg = w[1] - w[0];
        let len = seg.length();
        if len <= 1e-4 {
            continue;
        }
        let mut s = step - carry;
        while s <= len {
            out.push(w[0] + seg * (s / len));
            s += step;
        }
        carry = len - (s - step);
    }
    if out
        .last()
        .is_some_and(|l| (*l - pts[n - 1]).length() > step * 0.25)
    {
        out.push(pts[n - 1]);
    }
    out
}

fn box_blur(h: &mut [f32], radius: usize) {
    let n = h.len();
    let src = h.to_vec();
    for (i, out) in h.iter_mut().enumerate() {
        let lo = i.saturating_sub(radius);
        let hi = (i + radius).min(n - 1);
        *out = src[lo..=hi].iter().sum::<f32>() / (hi - lo + 1) as f32;
    }
}

/// Build the complete terrain, roads, bridges and building plots.
pub(super) fn build_terrain() -> Terrain {
    let n2 = GRID_N * GRID_N;
    // 1. Natural terrain.
    let mut height = Grid {
        data: (0..n2)
            .map(|i| natural_height(grid_coord(i % GRID_N), grid_coord(i / GRID_N)))
            .collect(),
    };
    let mut pad_w = Grid::filled(0.0);

    // 2. Big site pads: HQs sit on elevated fortified plateaus overlooking the valley;
    //    other sites flatten around their natural elevation (kept safely above the river).
    let big_pads: Vec<Pad> = sites()
        .iter()
        .map(|s| {
            let target = match s.kind {
                SiteKind::AxisHq | SiteKind::AlliesHq => HQ_PLATEAU_Z,
                _ => mean_height_in(&height, s.center, s.half, 0.0).max(FLOODPLAIN_Z + 4.0),
            };
            Pad {
                center: s.center,
                half: s.half,
                yaw: 0.0,
                corner: s.half.min_element() * 0.35,
                falloff: s.falloff,
                target,
            }
        })
        .collect();
    for pad in &big_pads {
        apply_pad(&mut height, &mut pad_w, pad, None);
    }

    // 3. Roads: sample, profile from the pre-road terrain, flatten bridge spans, grade-limit.
    let mut roads = Vec::new();
    let mut bridges = Vec::new();
    for (name, hw, ctrl) in road_specs() {
        let points = catmull_rom(&ctrl, ROAD_STEP);
        let mut heights: Vec<f32> = points.iter().map(|p| height.sample(p.x, p.y)).collect();
        for _ in 0..3 {
            box_blur(&mut heights, 8);
        }
        let mut fixed = vec![false; points.len()];
        let wet: Vec<bool> = points
            .iter()
            .map(|p| river_carve_weight(p.x, p.y) > 0.01)
            .collect();
        let mut i = 0;
        while i < points.len() {
            if !wet[i] {
                i += 1;
                continue;
            }
            let start = i;
            while i < points.len() && wet[i] {
                i += 1;
            }
            let lo = start.saturating_sub(3);
            let hi = (i + 2).min(points.len() - 1);
            let flat_lo = lo.saturating_sub(6);
            let flat_hi = (hi + 6).min(points.len() - 1);
            let raw_mean =
                heights[flat_lo..=flat_hi].iter().sum::<f32>() / (flat_hi - flat_lo + 1) as f32;
            let mean = raw_mean.max(RIVER_WATER_Z + 128.0);
            heights[flat_lo..=flat_hi].fill(mean);
            fixed[flat_lo..=flat_hi].fill(true);
            let pier_idx = (start..i)
                .max_by(|&a, &b| {
                    river_carve_weight(points[a].x, points[a].y)
                        .total_cmp(&river_carve_weight(points[b].x, points[b].y))
                })
                .unwrap_or(start);
            let pier = points[pier_idx];
            bridges.push(Bridge {
                a: points[lo],
                b: points[hi],
                deck_top: mean + 3.0,
                half_width: hw + 16.0,
                pier,
                bed_z: RIVER_BED_Z,
            });
        }
        let max_dh = MAX_GRADE * ROAD_STEP;
        for _ in 0..3 {
            let mut prev = heights[0];
            for (h, &pinned) in heights.iter_mut().zip(&fixed).skip(1) {
                if !pinned {
                    *h = h.clamp(prev - max_dh, prev + max_dh);
                }
                prev = *h;
            }
            let mut next = heights[heights.len() - 1];
            for (h, &pinned) in heights.iter_mut().zip(&fixed).rev().skip(1) {
                if !pinned {
                    *h = h.clamp(next - max_dh, next + max_dh);
                }
                next = *h;
            }
        }
        roads.push(Road {
            name,
            half_width: hw,
            points,
            heights,
        });
    }

    // 4. Rasterise roads (per-road nearest sample, blended across roads).
    let mut road_w = Grid::filled(0.0);
    let mut road_core = Grid::filled(0.0);
    let mut road_clear = Grid::filled(8_000.0);
    let mut sum_w = vec![0.0f32; n2];
    let mut sum_wh = vec![0.0f32; n2];
    let mut best_d = vec![f32::INFINITY; n2];
    let mut best_h = vec![0.0f32; n2];
    let mut touched = Vec::new();
    for road in &roads {
        let hw = road.half_width;
        let reach = hw + 48.0 + ROAD_SHOULDER + CELL;
        for (pts, hts) in road.points.windows(2).zip(road.heights.windows(2)) {
            let (a, b) = (pts[0], pts[1]);
            let (ha, hb) = (hts[0], hts[1]);
            for_each_cell_in(
                (a + b) * 0.5,
                reach + (b - a).length() * 0.5,
                |ix, iy, x, y| {
                    let (d, t) = seg_dist(Vec2::new(x, y), a, b);
                    let i = iy * GRID_N + ix;
                    if d < best_d[i] {
                        if best_d[i].is_infinite() {
                            touched.push(i);
                        }
                        best_d[i] = d;
                        best_h[i] = ha + (hb - ha) * t;
                    }
                },
            );
        }
        for &i in &touched {
            let d = best_d[i];
            let w = 1.0 - smoothstep(hw + 48.0, hw + 48.0 + ROAD_SHOULDER, d);
            sum_w[i] += w;
            sum_wh[i] += w * best_h[i];
            road_w.data[i] = road_w.data[i].max(w);
            let core = 1.0 - smoothstep(hw - 24.0, hw + 16.0, d);
            road_core.data[i] = road_core.data[i].max(core);
            road_clear.data[i] = road_clear.data[i].min(d - hw);
            best_d[i] = f32::INFINITY;
        }
        touched.clear();
    }
    for (((h, &w), &sw), &swh) in height
        .data
        .iter_mut()
        .zip(&road_w.data)
        .zip(&sum_w)
        .zip(&sum_wh)
    {
        if w > 0.0 && sw > 1e-6 {
            *h += (swh / sw - *h) * w;
        }
    }
    // Re-assert HQ / objective pads over road ends (roads were graded from them).
    for pad in &big_pads {
        apply_pad(&mut height, &mut pad_w, pad, Some(&road_core));
    }

    // 5. River channel carved cleanly down to RIVER_BED_Z (left open under bridges for the
    //    water volume).
    for (i, h) in height.data.iter_mut().enumerate() {
        let t = river_carve_weight(grid_coord(i % GRID_N), grid_coord(i / GRID_N));
        if t > 0.0 {
            *h += (RIVER_BED_Z - *h) * t;
        }
    }

    let mut terrain = Terrain {
        height,
        road: road_w,
        road_core,
        road_clear,
        pad: pad_w,
        roads,
        bridges,
        plots: Vec::new(),
        obstacles: Vec::new(),
        fields: Vec::new(),
        craters: Vec::new(),
    };

    // 6. Building plots along roads, then flatten them in two passes:
    //    Pass 1 blends broadly into the surrounding hills (320u falloff), and Pass 2 locks each
    //    plot's exact footprint flat (64u falloff) so neighbouring plots never tilt each other.
    place_all_plots(&mut terrain);
    let plots = terrain.plots.clone();
    for plot in &plots {
        let half = plot.kind.half_footprint() + Vec2::splat(48.0);
        let yaw = plot.yaw_deg.to_radians();
        let target = mean_height_in(&terrain.height, plot.center, half, yaw);
        let pad = Pad {
            center: plot.center,
            half,
            yaw,
            corner: 24.0,
            falloff: 320.0,
            target,
        };
        apply_pad(
            &mut terrain.height,
            &mut terrain.pad,
            &pad,
            Some(&terrain.road_core),
        );
    }
    for plot in &plots {
        let half = plot.kind.half_footprint() + Vec2::splat(24.0);
        let yaw = plot.yaw_deg.to_radians();
        let target = mean_height_in(
            &terrain.height,
            plot.center,
            plot.kind.half_footprint(),
            yaw,
        );
        let pad = Pad {
            center: plot.center,
            half,
            yaw,
            corner: 16.0,
            falloff: 64.0,
            target,
        };
        apply_pad(
            &mut terrain.height,
            &mut terrain.pad,
            &pad,
            Some(&terrain.road_core),
        );
    }
    terrain.fields = place_fields(&terrain);
    apply_micro_terrain(&mut terrain);

    // 7. Clamp and quantise to the stored 16-bit samples so every later query matches the
    //    collision heightfield exactly.
    let span = IRON_VALLEY_MAX_Z - IRON_VALLEY_MIN_Z;
    for h in &mut terrain.height.data {
        let z = h.clamp(IRON_VALLEY_MIN_Z + 8.0, IRON_VALLEY_MAX_Z - 8.0);
        let q = ((z - IRON_VALLEY_MIN_Z) / span * f32::from(u16::MAX)).round();
        *h = IRON_VALLEY_MIN_Z + q / f32::from(u16::MAX) * span;
    }

    // 8. Ground every building plot against the final quantised heightfield using a dense 5x5
    //    grid over its footprint. Enterable buildings sit at `hi` (capped at `lo + 12` so their
    //    -16..-24u plinths never float) while their raised +4..+8u floors stay cleanly above
    //    every terrain triangle with zero ground Z-fighting.
    for plot in &mut terrain.plots {
        let obb = plot.obb();
        let v = obb.u.perp();
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for iy in -2..=2 {
            let fy = iy as f32 * 0.5;
            for ix in -2..=2 {
                let fx = ix as f32 * 0.5;
                let p = obb.c + obb.u * (obb.half.x * fx) + v * (obb.half.y * fy);
                let h = terrain.height.sample(p.x, p.y);
                lo = lo.min(h);
                hi = hi.max(h);
            }
        }
        plot.z = if plot.kind.is_building() {
            hi.min(lo + 12.0)
        } else {
            lo - 1.0
        };
    }
    terrain
}

impl Terrain {
    /// Smallest terrain normal `z` sampled along every road centre line (vehicle drivability;
    /// bridge spans excluded, their decks are flat brushes).
    pub(super) fn min_road_normal_z(&self) -> f32 {
        let mut worst = 1.0f32;
        for road in &self.roads {
            for p in &road.points {
                let on_bridge = self.bridges.iter().any(|b| {
                    let mid = (b.a + b.b) * 0.5;
                    (*p - mid).length() <= (b.b - b.a).length() * 0.5 + 64.0
                });
                if !on_bridge {
                    worst = worst.min(self.height.normal(p.x, p.y).z);
                }
            }
        }
        worst
    }

    pub(super) fn road(&self, name: &str) -> &Road {
        self.roads
            .iter()
            .find(|r| r.name == name)
            .unwrap_or(&self.roads[0])
    }

    /// Whether an oriented footprint is clear of roads, the river, other plots and obstacles.
    fn footprint_ok(&self, obb: &Obb, road_margin: f32, check_slope: bool) -> bool {
        let lim = HALF - 3_500.0;
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for p in obb.samples() {
            if p.x.abs() > lim || p.y.abs() > lim {
                return false;
            }
            if self.road_clear.sample(p.x, p.y) < road_margin {
                return false;
            }
            if (p.x - river_x(p.y)).abs() < RIVER_CLEARANCE + 120.0 {
                return false;
            }
            let h = self.height.sample(p.x, p.y);
            lo = lo.min(h);
            hi = hi.max(h);
        }
        if check_slope && hi - lo > 220.0 {
            return false;
        }
        if self.bridges.iter().any(|b| {
            let mid = (b.a + b.b) * 0.5;
            (obb.c - mid).length() < (b.b - b.a).length() * 0.5 + obb.half.length() + 160.0
        }) {
            return false;
        }
        !self.plots.iter().any(|p| p.obb().overlaps(obb, 96.0))
            && !self.obstacles.iter().any(|o| o.overlaps(obb, 64.0))
    }

    /// Place `kind` beside `road` at sample `idx` on `side` (+1 left, -1 right); the front
    /// (local `-Y`) faces the road.
    fn try_roadside(
        &mut self,
        road: &Road,
        idx: usize,
        side: f32,
        kind: PropKind,
        setback: f32,
        cluster: u32,
    ) -> bool {
        let p = road.points[idx];
        let t = road.tangent(idx);
        let left = t.perp();
        let half = kind.half_footprint();
        let center = p + left * side * (road.half_width + setback + half.y);
        let to_road = -left * side;
        let yaw = to_road.x.atan2(-to_road.y);
        let obb = Obb::new(center, half, yaw);
        if !self.footprint_ok(&obb, 40.0, true) {
            return false;
        }
        self.plots.push(Plot {
            kind,
            center,
            yaw_deg: yaw.to_degrees(),
            z: 0.0,
            cluster,
        });
        true
    }
}

/// Village building programme: `(site, road, landmark, others, hlod cluster)`.
type VillageProgramme = (&'static str, &'static str, PropKind, Vec<PropKind>, u32);

fn village_programmes() -> Vec<VillageProgramme> {
    use PropKind::{Barn, Church, Cottage, Farmhouse, House, Warehouse};
    vec![
        (
            "westbrook",
            "north_road",
            Church,
            vec![
                House, Cottage, House, Farmhouse, Barn, Cottage, House, Cottage,
            ],
            2,
        ),
        (
            "eastvale",
            "south_road",
            Church,
            vec![
                House, Cottage, House, Farmhouse, Barn, Cottage, House, Cottage,
            ],
            7,
        ),
        (
            "kesselfeld",
            "south_road",
            Farmhouse,
            vec![Barn, Barn, Cottage, Warehouse, Cottage],
            3,
        ),
        (
            "hollow_farm",
            "north_road",
            Farmhouse,
            vec![Barn, Barn, Cottage, Warehouse, Cottage],
            6,
        ),
        (
            "millford_w",
            "highway",
            Church,
            vec![House, House, Cottage, House, Farmhouse, House, Cottage],
            4,
        ),
        (
            "millford_e",
            "highway",
            Warehouse,
            vec![House, Cottage, House, House, Barn, Cottage],
            5,
        ),
    ]
}

fn place_all_plots(t: &mut Terrain) {
    let mut rng = SplitMix64::new(0x1ab5_0f1e);
    // HQ, objective and depot structures (fixed layouts on flat pads).
    for (team_sign, cluster) in [(-1.0f32, 0u32), (1.0, 8)] {
        let cx = team_sign * HQ_X;
        let face = -team_sign; // towards the map centre
        // Front faces the enemy: local -Y -> world (+-1, 0).
        let yaw_front = if face > 0.0 { 90.0 } else { -90.0 };
        let place = |kind, x: f32, y: f32, yaw: f32| Plot {
            kind,
            center: Vec2::new(cx + face * x, y),
            yaw_deg: yaw,
            z: 0.0,
            cluster,
        };
        // Layout mirrors `HQ_LAYOUT` docs in showcase.rs: spawns at x -1240..-400, vehicle
        // lanes at |y| 1350..2150 driving out towards the front edge.
        t.plots
            .push(place(PropKind::Bunker, 1_300.0, 650.0, yaw_front));
        t.plots
            .push(place(PropKind::Bunker, 1_300.0, -650.0, yaw_front));
        // Concrete 3-bay HQ motor-pool garages (concept art 01): open bays face the plateau centre.
        for x in [-440.0f32, -1_000.0] {
            t.plots.push(place(PropKind::HqGarage, x, 2_440.0, 0.0));
            t.plots.push(place(PropKind::HqGarage, x, -2_440.0, 180.0));
        }
        // HQ communications radio mast behind the spawn area (clear of the central highway).
        t.plots
            .push(place(PropKind::RadioMast, -1_320.0, 760.0 * face, 0.0));
        // Camo-netted supply shelters flanking the central approach road behind the bunkers.
        let canopy_yaw = if face > 0.0 { 180.0 } else { 0.0 };
        t.plots
            .push(place(PropKind::CamoNetCanopy, 820.0, 940.0, canopy_yaw));
        t.plots
            .push(place(PropKind::CamoNetCanopy, 820.0, -940.0, canopy_yaw));
        for (x, y) in [
            (1_480.0, 2_520.0),
            (1_480.0, -2_520.0),
            (-1_420.0, 2_580.0),
            (-1_420.0, -2_580.0),
        ] {
            t.plots.push(place(PropKind::Watchtower, x, y, yaw_front));
        }
        for y in [-380.0f32, 380.0] {
            t.plots
                .push(place(PropKind::Sandbags, 1_650.0, y, yaw_front));
        }
    }
    t.obstacles.extend(hq_revetments());
    let radar = site("radar_hill").center;
    // Radar Hill summit compound (concept art 03, 06): two bunkers overlooking the valley &
    // river to the south/south-west, flanking watchtowers, perimeter sandbags, central
    // Würzburg-Riese radar dish, tall lattice radio mast, and camo-netted supply shelters.
    for (dx, dy, kind, yaw) in [
        (-420.0, -180.0, PropKind::Bunker, 15.0),
        (420.0, -210.0, PropKind::Bunker, -20.0),
        (-680.0, 220.0, PropKind::Watchtower, 0.0),
        (680.0, 200.0, PropKind::Watchtower, 0.0),
        (0.0, 220.0, PropKind::RadarDishLarge, 245.0),
        (250.0, 250.0, PropKind::RadioMast, 0.0),
        (-520.0, 420.0, PropKind::CamoNetCanopy, -35.0),
        (590.0, -20.0, PropKind::CamoNetCanopy, 180.0),
        (-160.0, -640.0, PropKind::Sandbags, 0.0),
        (160.0, -640.0, PropKind::Sandbags, 0.0),
        (-660.0, -260.0, PropKind::Sandbags, 90.0),
        (660.0, -260.0, PropKind::Sandbags, 90.0),
    ] {
        t.plots.push(Plot {
            kind,
            center: radar + Vec2::new(dx, dy),
            yaw_deg: yaw,
            z: 0.0,
            cluster: 1,
        });
    }
    let depot = site("rail_depot").center;
    // Rail Depot compound (concept art 04, 07): three warehouses facing the central gravel yard
    // and loading platform, twin rail tracks along the east edge, entrance bunker, watchtowers,
    // communications mast, and field supply canopy.
    for (dx, dy, kind, yaw) in [
        (-860.0, -520.0, PropKind::Warehouse, 90.0),
        (-860.0, 460.0, PropKind::Warehouse, 90.0),
        (-80.0, 820.0, PropKind::Warehouse, 0.0),
        (-1_260.0, -30.0, PropKind::Bunker, 90.0),
        (-1_360.0, -860.0, PropKind::Watchtower, 0.0),
        (1_160.0, 840.0, PropKind::Watchtower, 0.0),
        (-1_340.0, 380.0, PropKind::RadioMast, 0.0),
        (-240.0, -960.0, PropKind::CamoNetCanopy, 90.0),
        (-960.0, -20.0, PropKind::Sandbags, 90.0),
    ] {
        t.plots.push(Plot {
            kind,
            center: depot + Vec2::new(dx, dy),
            yaw_deg: yaw,
            z: 0.0,
            cluster: 9,
        });
    }
    // Loading platform and twin railway tracks on the depot yard (rendered as world brushes).
    t.obstacles.push(depot_platform());
    t.obstacles.extend(depot_rail_tracks());

    // Villages: a landmark at the square, then houses closely framing the square and continuing
    // outward along the road on both sides (concept art 02, 05, 08, 09).
    for (site_id, road_name, landmark, others, cluster) in village_programmes() {
        let before = t.plots.len();
        let wanted = others.len() + 1;
        let road = t.road(road_name).clone();
        let s = site(site_id);
        let k0 = road.closest(s.center);
        let n = road.points.len();
        let step = |k: usize, dir: i64, by: f32| -> usize {
            let delta = (by / ROAD_STEP).round() as i64 * dir;
            (k as i64 + delta).clamp(0, n as i64 - 1) as usize
        };
        // Landmark prominently framing the square (church north of the road in Millford/Westbrook).
        let land_side = match site_id {
            "millford_w" | "westbrook" | "hollow_farm" => 1.0,
            "millford_e" | "eastvale" | "kesselfeld" => -1.0,
            _ => {
                if rng.next_f32() < 0.5 {
                    1.0
                } else {
                    -1.0
                }
            }
        };
        let mut placed = false;
        for tries in 0..8 {
            let k = step(k0, if tries % 2 == 0 { 1 } else { -1 }, tries as f32 * 96.0);
            if t.try_roadside(&road, k, land_side, landmark, 160.0, cluster) {
                placed = true;
                break;
            }
        }
        if !placed {
            let _ = t.try_roadside(&road, k0, -land_side, landmark, 160.0, cluster);
        }
        // Cursors per (side, direction), starting right around the square perimeter so buildings
        // tightly frame the capture plaza before extending outward along the road.
        let start = (s.half.x * 0.55).max(260.0);
        let max_along = 2_800.0;
        let mut cursors = [[start; 2]; 2];
        'kinds: for (bi, &kind) in others.iter().enumerate() {
            let width = kind.half_footprint().x;
            for attempt in 0..4 {
                let slot = (bi + attempt) % 4;
                let (side_idx, dir_idx) = (slot % 2, slot / 2);
                let side = if side_idx == 0 { 1.0 } else { -1.0 };
                let dir = if dir_idx == 0 { 1 } else { -1 };
                while cursors[side_idx][dir_idx] + 2.0 * width < max_along {
                    let along = cursors[side_idx][dir_idx] + width;
                    let k = step(k0, dir, along);
                    let setback = rng.range(95.0, 210.0);
                    if t.try_roadside(&road, k, side, kind, setback, cluster) {
                        cursors[side_idx][dir_idx] = along + width + rng.range(110.0, 240.0);
                        continue 'kinds;
                    }
                    cursors[side_idx][dir_idx] += 140.0;
                }
            }
        }
        tracing::debug!(
            site = site_id,
            placed = t.plots.len() - before,
            wanted,
            "iron_valley village plots"
        );
    }
}

/// Concrete revetment walls behind each HQ's tank and truck pads (world brushes).
pub(super) fn hq_revetments() -> Vec<Obb> {
    let mut out = Vec::new();
    for team_sign in [-1.0f32, 1.0] {
        let cx = team_sign * HQ_X;
        let face = -team_sign;
        for sy in [-1.0f32, 1.0] {
            out.push(Obb::new(
                Vec2::new(cx + face * 20.0, sy * 1_750.0),
                Vec2::new(16.0, 600.0),
                0.0,
            ));
        }
    }
    out
}

/// Concrete loading platform on the rail depot yard (parallel to the twin tracks, concept art 07).
pub(super) fn depot_platform() -> Obb {
    Obb::new(
        site("rail_depot").center + Vec2::new(280.0, -80.0),
        Vec2::new(128.0, 520.0),
        0.0,
    )
}

/// Twin parallel railway track beds along the east edge of the Rail Depot yard (concept art 04, 07).
pub(super) fn depot_rail_tracks() -> [Obb; 2] {
    let c = site("rail_depot").center;
    [
        Obb::new(c + Vec2::new(500.0, -80.0), Vec2::new(56.0, 1_120.0), 0.0),
        Obb::new(c + Vec2::new(720.0, -80.0), Vec2::new(56.0, 1_120.0), 0.0),
    ]
}

fn place_fields(t: &Terrain) -> Vec<Field> {
    let mut rng = SplitMix64::new(0x00f1_e1d5);
    let mut out = Vec::new();

    let try_push =
        |obb: Obb, plowed: bool, out: &mut Vec<Field>| {
            if obb.samples().iter().any(|p| {
                t.road_clear.sample(p.x, p.y) < 70.0 || river_carve_weight(p.x, p.y) > 0.01
            }) {
                return;
            }
            if t.plots.iter().any(|p| p.obb().overlaps(&obb, 110.0))
                || t.obstacles.iter().any(|o| o.overlaps(&obb, 110.0))
                || out.iter().any(|f: &Field| f.obb.overlaps(&obb, 70.0))
            {
                return;
            }
            let slope_ok = obb
                .samples()
                .iter()
                .all(|p| t.height.normal(p.x, p.y).z > 0.90);
            if slope_ok {
                out.push(Field { obb, plowed });
            }
        };

    // Designed rectangular valley-floor agricultural plots (concept art 01, 03, 04, 08):
    // crisp plowed brown soil and mown pasture flanking Millford, both farms, and the villages.
    let designed: [(Vec2, Vec2, f32, bool); 18] = [
        // Central valley meadows north & south of Millford (concept art 01)
        (
            Vec2::new(-3_800.0, 3_600.0),
            Vec2::new(920.0, 560.0),
            0.08,
            true,
        ),
        (
            Vec2::new(-2_500.0, 5_600.0),
            Vec2::new(840.0, 500.0),
            0.06,
            true,
        ),
        (
            Vec2::new(3_400.0, 4_200.0),
            Vec2::new(880.0, 540.0),
            -0.05,
            true,
        ),
        (
            Vec2::new(-3_400.0, -3_800.0),
            Vec2::new(900.0, 560.0),
            -0.06,
            true,
        ),
        (
            Vec2::new(3_600.0, -4_200.0),
            Vec2::new(860.0, 520.0),
            0.07,
            false,
        ),
        // Hollow Farm northern flats (concept art 03)
        (
            Vec2::new(7_800.0, 12_600.0),
            Vec2::new(960.0, 560.0),
            0.14,
            true,
        ),
        (
            Vec2::new(9_800.0, 11_400.0),
            Vec2::new(820.0, 500.0),
            0.14,
            false,
        ),
        (
            Vec2::new(11_400.0, 5_800.0),
            Vec2::new(880.0, 520.0),
            -0.10,
            true,
        ),
        (
            Vec2::new(13_600.0, 9_800.0),
            Vec2::new(760.0, 480.0),
            0.12,
            true,
        ),
        // Kesselfeld Farm & Rail Depot flats (concept art 04)
        (
            Vec2::new(-7_800.0, -12_600.0),
            Vec2::new(960.0, 560.0),
            -0.14,
            true,
        ),
        (
            Vec2::new(-9_800.0, -11_400.0),
            Vec2::new(820.0, 500.0),
            -0.14,
            true,
        ),
        (
            Vec2::new(-11_400.0, -5_800.0),
            Vec2::new(880.0, 520.0),
            0.10,
            false,
        ),
        (
            Vec2::new(-7_600.0, -15_400.0),
            Vec2::new(820.0, 520.0),
            0.04,
            true,
        ),
        // Westbrook & Eastvale flanking plots (concept art 01, 08)
        (
            Vec2::new(-9_200.0, 11_600.0),
            Vec2::new(840.0, 500.0),
            0.22,
            true,
        ),
        (
            Vec2::new(-12_200.0, 5_800.0),
            Vec2::new(780.0, 480.0),
            -0.18,
            false,
        ),
        (
            Vec2::new(9_200.0, -11_600.0),
            Vec2::new(840.0, 500.0),
            -0.22,
            true,
        ),
        (
            Vec2::new(12_200.0, -5_800.0),
            Vec2::new(780.0, 480.0),
            0.18,
            true,
        ),
        (
            Vec2::new(2_600.0, -7_800.0),
            Vec2::new(860.0, 520.0),
            0.05,
            true,
        ),
    ];
    for (c, half, yaw, plowed) in designed {
        try_push(Obb::new(c, half, yaw), plowed, &mut out);
    }

    // Additional organic farm plots around the farms and villages.
    for s in sites()
        .iter()
        .filter(|s| matches!(s.kind, SiteKind::Farm | SiteKind::Village))
    {
        for i in 0..6 {
            let ang = i as f32 * 1.05 + rng.range(-0.25, 0.25);
            let dist = rng.range(1_700.0, 3_400.0);
            let c = s.center + Vec2::new(ang.cos(), ang.sin()) * dist;
            let obb = Obb::new(
                c,
                Vec2::new(rng.range(520.0, 860.0), rng.range(340.0, 560.0)),
                rng.range(-0.35, 0.35),
            );
            try_push(obb, i % 3 != 1, &mut out);
        }
    }
    out
}

/// Carve drainage swales, field bocage embankments, and battlefield shell craters strictly clear
/// of roads, pads, bridges, buildings, and the river channel.
fn apply_micro_terrain(t: &mut Terrain) {
    // 1. Drainage swales (cross-country infantry defilade trenches)
    for iy in 0..GRID_N {
        let y = grid_coord(iy);
        for ix in 0..GRID_N {
            let x = grid_coord(ix);
            let gw = gully_weight(x, y);
            if gw <= 0.001 {
                continue;
            }
            let i = iy * GRID_N + ix;
            let road_guard = smoothstep(220.0, 540.0, t.road_clear.data[i]);
            let pad_guard = 1.0 - smoothstep(0.02, 0.25, t.pad.data[i]);
            let river_guard = 1.0 - river_carve_weight(x, y);
            let mask = road_guard * pad_guard * river_guard;
            if mask <= 0.001 {
                continue;
            }
            let target_drop = 54.0 * gw * mask;
            let min_floor = RIVER_WATER_Z + 18.0;
            t.height.data[i] = (t.height.data[i] - target_drop).max(min_floor);
        }
    }

    // 2. Low bocage earthen embankments hugging outer edges of select fields
    for (idx, field) in t.fields.iter().enumerate() {
        if !idx.is_multiple_of(2) {
            continue;
        }
        let reach = field.obb.half.length() + 140.0;
        for_each_cell_in(field.obb.c, reach, |ix, iy, x, y| {
            let p = Vec2::new(x, y);
            let d = p - field.obb.c;
            let lx = d.dot(field.obb.u).abs() - field.obb.half.x;
            let ly = d.dot(field.obb.u.perp()).abs() - field.obb.half.y;
            let edge_d = lx.max(ly);
            if !(-20.0..=110.0).contains(&edge_d) || lx > 110.0 || ly > 110.0 {
                return;
            }
            let i = iy * GRID_N + ix;
            let road_guard = smoothstep(200.0, 420.0, t.road_clear.data[i]);
            let pad_guard = 1.0 - smoothstep(0.05, 0.30, t.pad.data[i]);
            let river_guard = 1.0 - smoothstep(0.0, 0.15, river_carve_weight(x, y));
            let bank = (1.0 - smoothstep(18.0, 95.0, (edge_d - 28.0).abs())) * 34.0;
            t.height.data[i] += bank * road_guard * pad_guard * river_guard;
        });
    }

    // 3. Artillery shell craters in contested mid-valley corridors
    let mut rng = SplitMix64::new(0x0c4a_7e45);
    let zones = [
        (Vec2::new(-3_800.0, 1_400.0), 2_200.0, 9),
        (Vec2::new(-3_800.0, -1_400.0), 2_200.0, 9),
        (Vec2::new(3_800.0, 1_400.0), 2_200.0, 9),
        (Vec2::new(3_800.0, -1_400.0), 2_200.0, 9),
        (Vec2::new(1_200.0, 12_200.0), 1_600.0, 7),
        (Vec2::new(-5_800.0, -12_800.0), 1_600.0, 7),
        (Vec2::new(-7_600.0, 6_600.0), 1_600.0, 6),
        (Vec2::new(7_600.0, -6_600.0), 1_600.0, 6),
    ];
    let mut craters = Vec::new();
    for (zone_c, zone_r, target_count) in zones {
        let mut placed = 0usize;
        for _ in 0..target_count * 8 {
            if placed >= target_count {
                break;
            }
            let ang = rng.range(0.0, std::f32::consts::TAU);
            let dist = rng.range(180.0, zone_r);
            let c = zone_c + Vec2::new(ang.cos(), ang.sin()) * dist;
            let rad = rng.range(130.0, 225.0);
            let depth = rng.range(30.0, 50.0);
            let ok = c.x.abs() < HALF - 1_200.0
                && c.y.abs() < HALF - 1_200.0
                && t.road_clear.sample(c.x, c.y) >= rad + 180.0
                && t.pad.sample(c.x, c.y) < 0.05
                && river_carve_weight(c.x, c.y) < 0.01
                && (c.x - river_x(c.y)).abs() >= 480.0 + rad
                && t.height.sample(c.x, c.y) >= RIVER_WATER_Z + 80.0
                && t.height.normal(c.x, c.y).z >= 0.86
                && !t.plots.iter().any(|pl| pl.obb().contains(c, rad + 140.0))
                && !t.obstacles.iter().any(|o| o.contains(c, rad + 120.0))
                && !t.fields.iter().any(|f| f.obb.contains(c, rad + 120.0))
                && !t.bridges.iter().any(|b| {
                    let mid = (b.a + b.b) * 0.5;
                    (c - mid).length() < (b.b - b.a).length() * 0.5 + rad + 360.0
                })
                && !craters
                    .iter()
                    .any(|prev: &Crater| (prev.center - c).length() < prev.radius + rad + 80.0);
            if !ok {
                continue;
            }
            craters.push(Crater {
                center: c,
                radius: rad,
                depth,
            });
            placed += 1;
        }
    }

    for cr in &craters {
        for_each_cell_in(cr.center, cr.radius * 1.35 + CELL, |ix, iy, x, y| {
            let d = (Vec2::new(x, y) - cr.center).length() / cr.radius;
            if d >= 1.35 {
                return;
            }
            let i = iy * GRID_N + ix;
            let rim = (-((d - 0.98) / 0.16).powi(2)).exp() * (cr.depth * 0.30);
            let bowl = (1.0 - smoothstep(0.15, 0.92, d)) * cr.depth;
            t.height.data[i] = (t.height.data[i] - bowl + rim).max(RIVER_WATER_Z + 12.0);
        });
    }
    t.craters = craters;
}
