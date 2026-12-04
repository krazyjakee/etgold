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

/// Centre-line `y` of the three road bridges (south road, highway, north road). Bridge spans keep
/// tight uniform abutments and a walkable towpath ledge under the deck on both banks.
pub(super) const BRIDGE_YS: [f32; 3] = [-12_000.0, 0.0, 12_000.0];
/// Gravel bar crest under a ford: wadeable, `RIVER_WATER_Z - FORD_Z = 26u` of water.
pub(super) const FORD_Z: f32 = RIVER_WATER_Z - 26.0;
/// Towpath ledge under every road bridge (`10u` above the water, ~100u clear under the deck).
pub(super) const TOWPATH_Z: f32 = RIVER_WATER_Z + 10.0;
/// Footbridge landing terraces on both banks (deck of a ~600u trestle span sits on them).
pub(super) const FOOTBRIDGE_LANDING_Z: f32 = RIVER_WATER_Z + 64.0;
/// Lowest allowed road bridge deck top (keeps the towpath passable under the deck).
const MIN_BRIDGE_DECK_Z: f32 = RIVER_WATER_Z + 150.0;
/// Along-river half length of the flat towpath ledge under a bridge before it ramps up.
const TOWPATH_FLAT_HALF: f32 = 430.0;
/// Towpath ramp grade (rise / run) from the ledge up to the bank top.
const TOWPATH_RAMP_GRADE: f32 = 0.32;

/// Walkable pebble beach / bank exit graded into one bank of the river: `(y_center, side,
/// half_len)` where `side` is `-1.0` (west bank) or `+1.0` (east bank). Together with the
/// two-sided [`RIVER_CROSSINGS`] they put a walkable exit on each bank at least every ~2,400u along
/// the playable river (bridges at [`BRIDGE_YS`] add towpath ramps), so swimmers can always get out.
pub(super) const RIVER_BEACHES: [(f32, f32, f32); 34] = [
    (-19_150.0, -1.0, 560.0),
    (-18_850.0, 1.0, 560.0),
    (-15_150.0, -1.0, 560.0),
    (-14_850.0, 1.0, 600.0),
    (-13_250.0, -1.0, 540.0),
    (-13_100.0, 1.0, 540.0),
    (-10_700.0, -1.0, 560.0),
    (-10_950.0, 1.0, 560.0),
    (-6_350.0, -1.0, 520.0),
    (-7_650.0, 1.0, 520.0),
    (-3_100.0, -1.0, 580.0),
    (-2_850.0, 1.0, 560.0),
    (-1_250.0, -1.0, 520.0),
    (-1_200.0, 1.0, 520.0),
    (1_150.0, -1.0, 520.0),
    (1_250.0, 1.0, 520.0),
    (2_900.0, -1.0, 560.0),
    (3_150.0, 1.0, 580.0),
    (7_650.0, -1.0, 520.0),
    (6_350.0, 1.0, 520.0),
    (8_900.0, -1.0, 580.0),
    (9_150.0, 1.0, 560.0),
    (10_850.0, -1.0, 540.0),
    (10_750.0, 1.0, 540.0),
    (13_100.0, -1.0, 540.0),
    (13_300.0, 1.0, 540.0),
    (15_100.0, -1.0, 580.0),
    (14_900.0, 1.0, 560.0),
    (18_850.0, -1.0, 560.0),
    (19_100.0, 1.0, 560.0),
    // Extra west-bank exits on the long Hill 214 / Rail Depot reach and the north gorge.
    (-17_050.0, -1.0, 420.0),
    (-17_000.0, 1.0, 420.0),
    (16_250.0, -1.0, 460.0),
    (16_150.0, 1.0, 460.0),
];

/// Two-sided river crossing shaped into the terrain: `(kind, y_center, half_len)`. Fords raise a
/// wadeable gravel bar across the whole channel, weirs and the wrecked rail bridge grade both
/// banks, footbridges narrow the channel between two landing terraces.
pub(super) const RIVER_CROSSINGS: [(CrossingKind, f32, f32); 7] = [
    (CrossingKind::WreckedRailBridge, -17_000.0, 300.0),
    (CrossingKind::Ford, -9_000.0, 340.0),
    (CrossingKind::Footbridge, -7_000.0, 150.0),
    (CrossingKind::Weir, -5_000.0, 260.0),
    (CrossingKind::Ford, 5_000.0, 360.0),
    (CrossingKind::Footbridge, 7_000.0, 150.0),
    (CrossingKind::Ford, 17_100.0, 340.0),
];

/// Meandering river centre line `x(y)` (flows south through the middle of the valley).
pub(super) fn river_x(y: f32) -> f32 {
    1_450.0 * (y / 5_600.0 + 0.25).sin()
        + 420.0 * (y / 2_100.0 + 1.1).sin()
        + 150.0 * (y / 950.0 + 2.0).sin()
        - 600.0
}

/// Millford watermill bank: `y` and bank side (`-1` west). The bank there is cut as a steep
/// quay so the mill's water wheel (local `+X`, x 196..276) hangs over the water.
const WATERMILL_Y: f32 = 1_900.0;
const WATERMILL_SIDE: f32 = -1.0;
/// Distance from the quay edge to the watermill centre (its body ends at local x ~150).
const WATERMILL_SETBACK: f32 = 160.0;

/// Watermill placement on the Millford west-bank quay: `(centre, yaw radians)` with local `+X`
/// facing the river (Plot `yaw_deg = yaw.to_degrees()`). The ground under the mill body is a
/// flat pad at floodplain level; the quay wall drops straight to the riverbed below the wheel.
pub(super) fn watermill_site() -> (Vec2, f32) {
    let y = WATERMILL_Y;
    let across = river_across(y);
    let d = river_bed_half_width(y) + 50.0 + WATERMILL_SETBACK;
    let center = Vec2::new(river_x(y), y) + across * (WATERMILL_SIDE * d);
    let face = across * -WATERMILL_SIDE;
    (center, face.y.atan2(face.x))
}

/// Unit vector across the river at `y`, pointing from the west bank to the east bank.
pub(super) fn river_across(y: f32) -> Vec2 {
    let dxdy = (river_x(y + 64.0) - river_x(y - 64.0)) / 128.0;
    Vec2::new(1.0, -dxdy).normalize_or(Vec2::X)
}

/// Half-width of the flat riverbed floor at world `y`.
#[inline]
pub(super) fn river_bed_half_width(y: f32) -> f32 {
    240.0 + 45.0 * (y / 1_700.0).sin()
}

/// Along-river window weight: `1` within `core` of `yc`, `0` beyond `half_len`.
#[inline]
fn along_window(y: f32, yc: f32, half_len: f32, core: f32) -> f32 {
    1.0 - smoothstep(core, half_len.max(core + 1.0), (y - yc).abs())
}

/// Bank-exit weight in `[0, 1]` at world `(x, y)` on the side of the river containing `x`: one
/// for the beaches, fords, weirs and the wrecked rail bridge (graded walkable banks).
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
        best = best.max(along_window(y, yc, half_len, half_len * 0.35));
    }
    for &(kind, yc, half_len) in &RIVER_CROSSINGS {
        if kind == CrossingKind::Footbridge {
            continue;
        }
        best = best.max(along_window(y, yc, half_len + 420.0, half_len));
    }
    best * side_blend
}

/// Ford gravel-bar weight in `[0, 1]` (raises the bed to [`FORD_Z`]; weirs get a lower sill).
fn river_ford_weight(y: f32) -> (f32, f32) {
    let mut best = (0.0_f32, RIVER_BED_Z);
    for &(kind, yc, half_len) in &RIVER_CROSSINGS {
        let crest = match kind {
            CrossingKind::Ford => FORD_Z,
            CrossingKind::Weir => RIVER_WATER_Z - 48.0,
            CrossingKind::WreckedRailBridge => RIVER_WATER_Z - 72.0,
            _ => continue,
        };
        let w = along_window(y, yc, half_len + 160.0, half_len * 0.55);
        if w > best.0 {
            best = (w, crest);
        }
    }
    best
}

/// Shelf (towpath ledge under a road bridge, or footbridge landing terrace) at `y`:
/// `(weight, shelf_z, inner_d, outer_d, upper_bank_width)` relative to the bed half-width.
fn river_shelf(y: f32) -> Option<(f32, f32, f32, f32, f32)> {
    for by in BRIDGE_YS {
        let dy = (y - by).abs();
        let ramp_len = (FLOODPLAIN_Z + 40.0 - TOWPATH_Z) / TOWPATH_RAMP_GRADE;
        if dy < TOWPATH_FLAT_HALF + ramp_len {
            let z = TOWPATH_Z + (dy - TOWPATH_FLAT_HALF).max(0.0) * TOWPATH_RAMP_GRADE;
            let w = 1.0 - smoothstep(ramp_len * 0.75, ramp_len, dy - TOWPATH_FLAT_HALF);
            return Some((w, z, 24.0, 152.0, 230.0));
        }
    }
    for &(kind, yc, half_len) in &RIVER_CROSSINGS {
        if kind != CrossingKind::Footbridge {
            continue;
        }
        let w = along_window(y, yc, half_len + 220.0, half_len);
        if w > 0.0 {
            return Some((w, FOOTBRIDGE_LANDING_Z, 20.0, 190.0, 520.0));
        }
    }
    None
}

/// River channel shape at `(x, y)`: `(carve weight, target height)`. The final terrain is
/// `h + (target - h) * weight`: `1` on the riverbed floor, smoothly falling to `0` at the top of
/// the bank.
///
/// Banks vary organically in width (breaking up the canal/trench silhouette) and stay steep, an
/// obstacle, except at the walkable exits ([`RIVER_BEACHES`], [`RIVER_CROSSINGS`]) where they
/// widen to gentle graded slopes (`normal.z >= 0.85`). Fords raise a wadeable gravel bar across
/// the channel; road bridges at [`BRIDGE_YS`] get a towpath ledge cut into both banks under the
/// deck that ramps up to the bank top; footbridges sit on two landing terraces. The channel
/// terminates cleanly inside the closing mountain walls beyond [`RIVER_WATER_END_Y`].
pub(super) fn river_shape(x: f32, y: f32) -> (f32, f32) {
    let end_fade = 1.0 - smoothstep(RIVER_END_Y + 600.0, RIVER_WATER_END_Y + 450.0, y.abs());
    if end_fade <= 0.0 {
        return (0.0, RIVER_BED_Z);
    }
    let dx = x - river_x(y);
    let d = dx.abs();
    if d > 1_400.0 {
        return (0.0, RIVER_BED_Z);
    }
    let side = if dx >= 0.0 { 1.0 } else { -1.0 };
    let beach = river_beach_weight(x, y);
    let near_bridge = BRIDGE_YS
        .into_iter()
        .map(|by| 1.0 - smoothstep(420.0, 960.0, (y - by).abs()))
        .fold(0.0_f32, f32::max);
    let organic = (70.0 * (y / 1_350.0 + side * 1.4).sin() + 40.0 * (y / 620.0 - side * 0.8).cos())
        * (1.0 - near_bridge);
    let base_bank = (300.0 + organic).clamp(235.0, 400.0);
    // Exits pull the inner shelf slightly closer and widen the outer ramp to 720u.
    let bed = river_bed_half_width(y) - 40.0 * beach;
    let bank_w = base_bank + (720.0 - base_bank) * beach;
    let mut w = 1.0 - smoothstep(bed, bed + bank_w, d);
    let (ford_w, ford_z) = river_ford_weight(y);
    let mut target = RIVER_BED_Z + (ford_z - RIVER_BED_Z) * ford_w;
    if let Some((sw, shelf_z, inner, outer, upper)) = river_shelf(y) {
        let bed_s = river_bed_half_width(y) - if shelf_z > TOWPATH_Z + 1.0 { 70.0 } else { 0.0 };
        let d0 = bed_s + inner;
        let d1 = bed_s + outer;
        let w_shelf = 1.0 - smoothstep(d1, d1 + upper, d);
        let t_shelf = target + (shelf_z - target) * smoothstep(d0 - 36.0, d0, d);
        w += (w_shelf - w) * sw;
        target += (t_shelf - target) * sw;
    }
    // Watermill quay: a near-vertical bank wall right at the bed edge on one side.
    if (side - WATERMILL_SIDE).abs() < 0.5 {
        let q = along_window(y, WATERMILL_Y, 520.0, 330.0);
        if q > 0.0 {
            let bed_q = river_bed_half_width(y);
            let w_quay = 1.0 - smoothstep(bed_q + 20.0, bed_q + 64.0, d);
            w += (w_quay - w) * q;
        }
    }
    (w.clamp(0.0, 1.0) * end_fade, target)
}

/// River carve weight (`1` on the riverbed floor, smoothly falling to `0` at the top of the bank).
pub(super) fn river_carve_weight(x: f32, y: f32) -> f32 {
    river_shape(x, y).0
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

/// Designed hills. The two halves deliberately differ: the Axis (west) side has Westbrook's craggy
/// bluff, the long Iron Ridge and Hill 214 over an open Kesselfeld plain; the Allied (east) side
/// has Hollow Farm sunk in a ring of knolls, Eastvale's bluff and broken knolls south of the
/// highway.
const HILLS: [Hill; 15] = [
    // Hill 214 rising directly behind (south-west of) the Rail Depot (concept art 04, 07).
    Hill {
        c: Vec2::new(-7_000.0, -18_200.0),
        r: 3_400.0,
        h: 660.0,
    },
    // Craggy bluff behind Westbrook Village (concept art 08).
    Hill {
        c: Vec2::new(-14_600.0, 10_600.0),
        r: 3_000.0,
        h: 700.0,
    },
    // Low knoll east of the open Kesselfeld plain.
    Hill {
        c: Vec2::new(-8_000.0, -9_800.0),
        r: 1_900.0,
        h: 190.0,
    },
    // Lindenhöhe: rounded hill between the Westbrook lane and the highway.
    Hill {
        c: Vec2::new(-6_400.0, 4_600.0),
        r: 2_300.0,
        h: 300.0,
    },
    // West-bank outer flank hill behind Kesselfeld.
    Hill {
        c: Vec2::new(-16_400.0, -11_600.0),
        r: 2_800.0,
        h: 460.0,
    },
    // Hollow Farm: a ring of knolls around the farm hollow.
    Hill {
        c: Vec2::new(15_400.0, 10_600.0),
        r: 2_500.0,
        h: 500.0,
    },
    Hill {
        c: Vec2::new(10_400.0, 10_900.0),
        r: 2_000.0,
        h: 340.0,
    },
    Hill {
        c: Vec2::new(10_000.0, 5_000.0),
        r: 1_700.0,
        h: 240.0,
    },
    Hill {
        c: Vec2::new(15_700.0, 5_400.0),
        r: 1_700.0,
        h: 220.0,
    },
    // Rocky bluff south-east of Eastvale Village (concept art 04).
    Hill {
        c: Vec2::new(14_600.0, -11_200.0),
        r: 3_000.0,
        h: 620.0,
    },
    // Broken knolls south of the highway on the east bank.
    Hill {
        c: Vec2::new(6_600.0, -4_600.0),
        r: 1_900.0,
        h: 250.0,
    },
    Hill {
        c: Vec2::new(8_200.0, -10_600.0),
        r: 1_600.0,
        h: 210.0,
    },
    // Northern flank massif east of Radar Hill.
    Hill {
        c: Vec2::new(9_600.0, 18_400.0),
        r: 3_200.0,
        h: 560.0,
    },
    // Southern flank hill south-east of the Rail Depot river reach.
    Hill {
        c: Vec2::new(8_400.0, -18_400.0),
        r: 3_000.0,
        h: 520.0,
    },
    // North-west spur shoulder above the Westbrook road.
    Hill {
        c: Vec2::new(-6_000.0, 15_600.0),
        r: 2_400.0,
        h: 380.0,
    },
];

const RIDGES: [Ridge; 6] = [
    // "Iron Ridge": one long ridge north of the western highway approach.
    Ridge {
        a: Vec2::new(-16_200.0, 3_500.0),
        b: Vec2::new(-7_800.0, 2_500.0),
        w: 1_400.0,
        h: 440.0,
    },
    // Low broken ridge south of the western highway.
    Ridge {
        a: Vec2::new(-15_400.0, -3_700.0),
        b: Vec2::new(-11_200.0, -3_000.0),
        w: 1_100.0,
        h: 260.0,
    },
    // Eastern highway: the main ridge runs south of the road ...
    Ridge {
        a: Vec2::new(15_800.0, -3_300.0),
        b: Vec2::new(8_000.0, -2_300.0),
        w: 1_400.0,
        h: 420.0,
    },
    // ... with a short low rise to the north.
    Ridge {
        a: Vec2::new(15_000.0, 3_100.0),
        b: Vec2::new(11_200.0, 2_600.0),
        w: 1_000.0,
        h: 230.0,
    },
    // Long north-west and south-east Alpine spurs.
    Ridge {
        a: Vec2::new(-9_600.0, 16_600.0),
        b: Vec2::new(-4_400.0, 21_000.0),
        w: 1_750.0,
        h: 720.0,
    },
    Ridge {
        a: Vec2::new(10_600.0, -15_200.0),
        b: Vec2::new(5_400.0, -20_800.0),
        w: 1_650.0,
        h: 680.0,
    },
];

/// Radar Hill summit centre (east of the northern river reach, concept art 01, 03, 06).
const RADAR_HILL_CENTER: Vec2 = Vec2::new(2_700.0, 15_000.0);
/// Radius of Radar Hill's flat summit compound plateau.
const RADAR_PLATEAU_R: f32 = 1_080.0;
/// Height of Radar Hill's summit above the surrounding valley floor.
const RADAR_RISE: f32 = 1_150.0;
/// Radar Hill's south-east road spur: crest from the plateau edge down to the hairpin.
const RADAR_SPUR: (Vec2, Vec2) = (Vec2::new(3_450.0, 14_200.0), Vec2::new(7_300.0, 12_350.0));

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

/// Radar Hill landmark relief added on top of the valley floor (concept art 01, 06): a broad flat
/// summit plateau, sheer cliffs on the north and east faces, craggy terraces stepping down the
/// west face to the river, a walkable south face, and a south-east spur carrying the switchback
/// track.
fn radar_hill_relief(x: f32, y: f32, d_r: f32) -> f32 {
    let p = Vec2::new(x, y);
    let rel = p - RADAR_HILL_CENTER;
    let d = rel.length();
    if d > 6_200.0 {
        return 0.0;
    }
    let dir = rel / d.max(1.0);
    // Facing sectors: cliffs N..E, terraces W/SW, walkable S/SE.
    let cliff = smoothstep(0.22, 0.62, dir.dot(Vec2::new(0.643, 0.766)));
    let terr = smoothstep(0.25, 0.70, dir.dot(Vec2::new(-0.985, -0.174)));
    let mut fall = 2_050.0 + (380.0 - 2_050.0) * cliff;
    fall += (1_650.0 - fall) * terr;
    let outline = 110.0 * fbm(x / 700.0, y / 700.0, 3, 0.5, 31);
    let r0 = RADAR_PLATEAU_R + outline * (1.0 - smoothstep(0.6, 0.95, 1.0 - cliff));
    let base = 1.0 - smoothstep(r0, r0 + fall, d);
    let mut h = RADAR_RISE * base;
    // Stepped rock terraces (treads + steep risers) on the west face and partly on the cliffs.
    let step = 250.0;
    let k = (h / step).floor();
    let f = h / step - k;
    let terraced = step * (k + smoothstep(0.45, 1.0, f));
    h += (terraced - h) * (terr + 0.6 * cliff + 0.25).min(1.0) * smoothstep(0.02, 0.10, base);
    // South-east spur ridge carrying the track up to the summit gate.
    let (sd, st) = seg_dist(p, RADAR_SPUR.0, RADAR_SPUR.1);
    let spur = RADAR_RISE * (0.9 - 0.56 * st) * bump(sd / 1_500.0);
    h = h.max(spur);
    // Craggy flanks (never on the plateau, softer on the walkable south face).
    let flank = smoothstep(r0 - 40.0, r0 + 260.0, d) * smoothstep(0.0, 0.2, base);
    let crag = ridged(x / 900.0, y / 900.0, 4, 29) - 0.45
        + 0.6 * (ridged(x / 380.0, y / 380.0, 3, 30) - 0.45);
    h += crag * flank * (90.0 + 230.0 * (cliff + terr).min(1.0)) * smoothstep(0.03, 0.2, base);
    // Keep the river corridor carved cleanly below the west terraces.
    h * smoothstep(560.0, 1_050.0, d_r)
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
    h += radar_hill_relief(x, y, d_r);
    for ridge in &RIDGES {
        let (d, _) = seg_dist(p, ridge.a, ridge.b);
        if d < ridge.w {
            let crest = 0.72 + 0.28 * ridged(x / 2_200.0, y / 2_200.0, 4, 21);
            h += ridge.h * bump(d / ridge.w) * crest * bank_flat;
        }
    }
    h + mountain_wall(x, y, d_r)
}

/// Noisy distance inside the world edge used to shape the mountain wall.
fn rim_inset(x: f32, y: f32) -> f32 {
    let (ax, ay) = (x.abs() / HALF, y.abs() / HALF);
    let r = (ax.powi(8) + ay.powi(8)).powf(0.125) * HALF;
    (HALF - r) + 520.0 * fbm(x / 3_600.0, y / 3_600.0, 3, 0.5, 16)
}

/// Weight (`0..1`) of the cliff band and peaks of the mountain wall: earthworks (HQ plateau
/// falloffs) never soften it, so the valley stays sealed.
fn rim_wall_mask(x: f32, y: f32) -> f32 {
    smoothstep(3_350.0, 2_950.0, rim_inset(x, y))
}

/// Perimeter Alpine mountain wall enclosing the valley: a short foothill apron, then a steep
/// rock wall rising ~1,150u over ~650u just outside [`playable_bounds`], then craggy peaks to
/// the world edge. A gorge lets the river in from the north and out to the south, closing
/// completely behind both river-end dams so players never see the map edge.
fn mountain_wall(x: f32, y: f32, d_r: f32) -> f32 {
    let e_w = rim_inset(x, y);
    let apron = smoothstep(4_500.0, 3_250.0, e_w);
    if apron <= 0.0 {
        return 0.0;
    }
    let wall = smoothstep(3_250.0, 2_600.0, e_w);
    let crest = smoothstep(2_600.0, 200.0, e_w);
    let river_gorge = if y.abs() > 17_500.0 {
        let pass = smoothstep(700.0, 4_200.0, d_r);
        let end_close = smoothstep(RIVER_END_Y + 150.0, RIVER_WATER_END_Y + 950.0, y.abs());
        pass.max(end_close)
    } else {
        1.0
    };
    let peaks = 1_050.0 * ridged(x / 4_800.0, y / 4_800.0, 5, 17)
        + 420.0 * ridged(x / 1_600.0, y / 1_600.0, 3, 18);
    let buttress = 160.0 * ridged(x / 900.0, y / 900.0, 3, 19) * wall * (1.0 - crest);
    river_gorge * (apron * 170.0 + wall * 1_150.0 + crest * (440.0 + peaks) + buttress)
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
            Vec2::new(-10_400.0, 9_000.0),
            Vec2::new(680.0, 560.0),
            720.0,
        ),
        site(
            "kesselfeld",
            SiteKind::Farm,
            Vec2::new(-13_000.0, -5_400.0),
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
            Vec2::new(12_800.0, 8_000.0),
            Vec2::new(600.0, 500.0),
            700.0,
        ),
        site(
            "eastvale",
            SiteKind::Village,
            Vec2::new(10_600.0, -7_000.0),
            Vec2::new(680.0, 560.0),
            720.0,
        ),
        site(
            "radar_hill",
            SiteKind::Hill,
            RADAR_HILL_CENTER,
            Vec2::new(900.0, 860.0),
            200.0,
        ),
        site(
            "rail_depot",
            SiteKind::Depot,
            Vec2::new(-4_000.0, -15_000.0),
            Vec2::new(1_550.0, 1_100.0),
            850.0,
        ),
    ]
}

/// XY rectangle inside the mountain rim where play is allowed `(mins, maxs)`.
pub(super) fn playable_bounds() -> (Vec2, Vec2) {
    (Vec2::splat(-PLAYABLE_HALF), Vec2::splat(PLAYABLE_HALF))
}

/// Half-extent of the playable square inside the mountain rim.
pub(super) const PLAYABLE_HALF: f32 = 21_120.0;

pub(super) fn site(id: &str) -> Site {
    sites()
        .into_iter()
        .find(|s| s.id == id)
        .unwrap_or_else(|| sites().remove(0))
}

/// Road control polylines: `(name, half_width, control points)`.
///
/// Routes are deliberately asymmetric: the Westbrook lane curves round the Lindenhöhe as a sunken
/// hollow way, the Kesselfeld lane runs straight across the open plain between ditches, the Hollow
/// Farm lane climbs out of the farm hollow in a cutting, and the Eastvale lane winds between the
/// knolls. The Radar Hill track climbs the south-east spur with one hairpin (grade <= 15%).
fn road_specs() -> Vec<(&'static str, f32, Vec<Vec2>)> {
    let c = |id: &str| site(id).center;
    let v = Vec2::new;
    let [south_y, _, north_y] = BRIDGE_YS;
    let north_x = river_x(north_y);
    let south_x = river_x(south_y);
    let radar = RADAR_HILL_CENTER;
    vec![
        (
            "highway",
            224.0,
            vec![
                v(-HQ_X - 900.0, 0.0),
                v(-17_000.0, 120.0),
                v(-13_600.0, -380.0),
                v(-9_400.0, -520.0),
                v(-5_200.0, 160.0),
                c("millford_w"),
                v(river_x(80.0) - 660.0, 80.0),
                v(river_x(-80.0) + 660.0, -80.0),
                c("millford_e"),
                v(4_600.0, -600.0),
                v(8_200.0, -100.0),
                v(12_000.0, 520.0),
                v(15_800.0, 260.0),
                v(17_200.0, -100.0),
                v(HQ_X + 900.0, 0.0),
            ],
        ),
        (
            "north_road",
            176.0,
            vec![
                v(-18_700.0, 2_200.0),
                v(-16_200.0, 4_600.0),
                v(-13_400.0, 7_200.0),
                c("westbrook"),
                v(-7_600.0, 10_400.0),
                v(-4_600.0, 11_400.0),
                v(north_x - 860.0, north_y - 50.0),
                v(north_x + 860.0, north_y + 50.0),
                v(4_400.0, 11_600.0),
                v(7_600.0, 10_400.0),
                c("hollow_farm"),
                v(15_200.0, 5_800.0),
                v(17_400.0, 3_600.0),
                v(18_700.0, 2_200.0),
            ],
        ),
        (
            "south_road",
            176.0,
            vec![
                v(-18_700.0, -2_200.0),
                v(-16_200.0, -3_900.0),
                c("kesselfeld"),
                v(-10_000.0, -7_600.0),
                v(-6_400.0, -10_200.0),
                v(south_x - 860.0, south_y + 50.0),
                v(south_x + 860.0, south_y - 50.0),
                v(2_800.0, -11_600.0),
                v(6_800.0, -9_600.0),
                c("eastvale"),
                v(13_800.0, -5_400.0),
                v(16_600.0, -4_000.0),
                v(18_700.0, -2_200.0),
            ],
        ),
        (
            "westbrook_lane",
            160.0,
            vec![
                c("westbrook"),
                v(-8_600.0, 6_800.0),
                v(-5_200.0, 3_700.0),
                v(-3_300.0, 1_500.0),
                v(-2_600.0, 330.0),
            ],
        ),
        (
            "kesselfeld_lane",
            160.0,
            vec![
                c("kesselfeld"),
                v(-9_600.0, -4_400.0),
                v(-6_000.0, -2_800.0),
                v(-3_600.0, -1_200.0),
                v(-2_500.0, 150.0),
            ],
        ),
        (
            "hollow_lane",
            160.0,
            vec![
                c("hollow_farm"),
                v(10_200.0, 7_000.0),
                v(7_600.0, 5_400.0),
                v(5_000.0, 3_200.0),
                v(3_500.0, 900.0),
                v(3_000.0, -420.0),
            ],
        ),
        (
            "eastvale_lane",
            160.0,
            vec![
                c("eastvale"),
                v(8_400.0, -5_400.0),
                v(6_900.0, -2_300.0),
                v(4_400.0, -900.0),
                v(3_500.0, -540.0),
            ],
        ),
        (
            // Track leaving the north road east of the bridge, running east along the foot of
            // Radar Hill's south-east spur, turning on a hairpin and climbing the spur crest to the
            // summit compound gate (concept art 03, 06; grade <= 15%).
            "radar_track",
            144.0,
            vec![
                v(4_400.0, 11_600.0),
                v(6_300.0, 11_980.0),
                v(7_700.0, 12_500.0),
                v(5_700.0, 13_280.0),
                v(4_250.0, 13_980.0),
                radar + v(500.0, -850.0),
            ],
        ),
        (
            "depot_track",
            168.0,
            vec![
                v(-4_700.0, -11_050.0),
                v(-4_900.0, -12_600.0),
                v(-4_400.0, -13_800.0),
                c("rail_depot"),
            ],
        ),
    ]
}

/// Sunken lanes (hollow ways): `(road, from, to, depth)`. The carriageway is cut `depth` below
/// the surrounding fields between steep banks (infantry cover), with tank exits graded back to
/// field level at both ends and every [`SUNKEN_EXIT_SPACING`] along the stretch.
const SUNKEN_LANES: [(&str, Vec2, Vec2, f32); 5] = [
    (
        "westbrook_lane",
        Vec2::new(-8_600.0, 6_800.0),
        Vec2::new(-4_300.0, 2_600.0),
        84.0,
    ),
    (
        "hollow_lane",
        Vec2::new(10_600.0, 7_200.0),
        Vec2::new(6_200.0, 4_300.0),
        76.0,
    ),
    (
        "north_road",
        Vec2::new(-7_600.0, 10_400.0),
        Vec2::new(-5_000.0, 11_300.0),
        64.0,
    ),
    (
        "south_road",
        Vec2::new(3_200.0, -11_500.0),
        Vec2::new(6_400.0, -9_700.0),
        60.0,
    ),
    (
        "eastvale_lane",
        Vec2::new(8_200.0, -5_000.0),
        Vec2::new(6_800.0, -2_400.0),
        56.0,
    ),
];
/// Arc-length spacing of graded tank exits along a sunken lane.
const SUNKEN_EXIT_SPACING: f32 = 2_400.0;
/// Roadside drainage ditches: `(road, from, to)`, a ~34u deep V either side of the carriageway.
const ROAD_DITCHES: [(&str, Vec2, Vec2); 6] = [
    (
        "highway",
        Vec2::new(-15_200.0, -100.0),
        Vec2::new(-6_200.0, -200.0),
    ),
    (
        "highway",
        Vec2::new(5_200.0, -500.0),
        Vec2::new(14_200.0, 420.0),
    ),
    (
        "kesselfeld_lane",
        Vec2::new(-11_800.0, -5_000.0),
        Vec2::new(-4_200.0, -1_800.0),
    ),
    (
        "eastvale_lane",
        Vec2::new(10_000.0, -6_600.0),
        Vec2::new(8_600.0, -5_500.0),
    ),
    (
        "south_road",
        Vec2::new(-12_400.0, -5_800.0),
        Vec2::new(-7_000.0, -9_500.0),
    ),
    (
        "north_road",
        Vec2::new(8_000.0, 10_200.0),
        Vec2::new(14_600.0, 6_600.0),
    ),
];
/// Depth of a roadside ditch.
const DITCH_DEPTH: f32 = 34.0;

/// Per-sample `(cut depth, shoulder width, ditch weight)` profiles for `road`.
fn road_profiles(name: &str, points: &[Vec2]) -> (Vec<f32>, Vec<f32>, Vec<f32>) {
    let n = points.len();
    let closest = |p: Vec2| {
        points
            .iter()
            .enumerate()
            .min_by(|a, b| {
                (*a.1 - p)
                    .length_squared()
                    .total_cmp(&(*b.1 - p).length_squared())
            })
            .map_or(0, |(i, _)| i)
    };
    let mut cut = vec![0.0f32; n];
    let mut sunk = vec![0.0f32; n];
    let mut ditch = vec![0.0f32; n];
    let ramp = 400.0 / ROAD_STEP;
    for &(road, a, b, depth) in &SUNKEN_LANES {
        if road != name {
            continue;
        }
        let (i0, i1) = {
            let (x, y) = (closest(a), closest(b));
            (x.min(y), x.max(y))
        };
        for i in i0..=i1 {
            let s = (i - i0) as f32;
            let e = (i1 - i) as f32;
            let ends = smoothstep(0.0, ramp, s) * smoothstep(0.0, ramp, e);
            // Periodic tank exits: the lane rises back to field level for ~260u.
            let period = SUNKEN_EXIT_SPACING / ROAD_STEP;
            let along = if (i1 - i0) as f32 > 1.5 * period {
                let m = s % period;
                ends * smoothstep(2.0, 2.0 + ramp, m.min(period - m))
            } else {
                ends
            };
            cut[i] = cut[i].max(depth * along);
            sunk[i] = sunk[i].max(along);
        }
    }
    for &(road, a, b) in &ROAD_DITCHES {
        if road != name {
            continue;
        }
        let (i0, i1) = {
            let (x, y) = (closest(a), closest(b));
            (x.min(y), x.max(y))
        };
        for (i, d) in ditch.iter_mut().enumerate().take(i1 + 1).skip(i0) {
            let s = (i - i0) as f32;
            let e = (i1 - i) as f32;
            *d = d.max(smoothstep(0.0, 4.0, s) * smoothstep(0.0, 4.0, e));
        }
    }
    let shoulder = sunk
        .iter()
        .map(|&w| ROAD_SHOULDER + (120.0 - ROAD_SHOULDER) * w)
        .collect();
    (cut, shoulder, ditch)
}

/// Sampled, graded road.
#[derive(Debug, Clone)]
pub(super) struct Road {
    pub(super) name: &'static str,
    pub(super) half_width: f32,
    pub(super) points: Vec<Vec2>,
    pub(super) heights: Vec<f32>,
    /// Roadside ditch weight per sample (`0..1`).
    pub(super) ditch: Vec<f32>,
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

/// Minor fortified position on a long hop between capture sites (flat pad, dressed by M5).
#[derive(Debug, Clone)]
pub(super) struct Strongpoint {
    pub id: &'static str,
    pub name: &'static str,
    pub center: Vec2,
    /// Facing (radians, world XY) towards the expected threat axis.
    pub yaw: f32,
    pub region_id: &'static str,
}

/// Kind of non-bridge river crossing / bank exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CrossingKind {
    /// Raised gravel bar: wadeable shallow water across the full channel.
    Ford,
    /// Walkable pebble beach / bank exit on one or both banks.
    Beach,
    /// Infantry footbridge position (graded landings on both banks).
    Footbridge,
    /// Low weir crest position (graded landings on both banks).
    Weir,
    /// Collapsed rail bridge position near the Rail Depot (graded abutments).
    WreckedRailBridge,
}

/// Non-bridge river crossing or bank exit shaped into the terrain.
#[derive(Debug, Clone)]
pub(super) struct Crossing {
    pub kind: CrossingKind,
    pub center: Vec2,
    /// unit vector pointing across the river, west bank -> east bank
    pub across: Vec2,
    pub half_width: f32,
}

/// Fully synthesised Iron Valley terrain and layout.
pub(super) struct Terrain {
    /// Minor fortified positions splitting the long hops (see `STRONGPOINT_SPECS`).
    pub strongpoints: Vec<Strongpoint>,
    /// Every non-bridge river crossing / bank exit.
    pub crossings: Vec<Crossing>,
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
    /// Capture-site compounds (walls, cover pieces, slots; see `showcase/compounds.rs`).
    pub(super) compounds: Vec<super::compounds::Compound>,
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

/// Designed minor strongpoints: `(id, name, owning region, nominal XY, threat site)`.
///
/// The design goal is that no on-foot hop between fighting positions (capture sites, HQ exits and
/// strongpoints) takes more than ~20 s at 320 u/s, so every territory link is split into legs of
/// at most ~6,400u of walking: one strongpoint on the shorter links, two in a chain on the
/// longest ones (Westbrook - Radar Hill, Kesselfeld - Millford, Rail Depot - Eastvale, Millford -
/// Hollow Farm, Radar Hill - Hollow Farm). Nominal points were picked on walkable-grid travel times and are mirrored
/// roughly point-symmetrically between the two halves of the valley. Each is then nudged onto
/// the nearest flat ground strictly inside its region's territory box, clear of roads, the river
/// and capture sites, and faces the threat site (the far end of its link).
const STRONGPOINT_SPECS: [(&str, &str, &str, [f32; 2], &str); 17] = [
    // Axis HQ - Westbrook / Kesselfeld exits.
    (
        "sp_schaeferkopf",
        "Schäferkopf Post",
        "westbrook",
        [-14_500.0, 4_950.0],
        "axis_hq",
    ),
    (
        "sp_ziegelei",
        "Ziegelei Trench",
        "kesselfeld",
        [-15_000.0, -2_750.0],
        "axis_hq",
    ),
    // Westbrook - Radar Hill (two).
    (
        "sp_kraehenwald",
        "Krähenwald Picket",
        "westbrook",
        [-6_500.0, 12_750.0],
        "radar_hill",
    ),
    (
        "sp_north_bridgehead",
        "North Bridgehead",
        "radar_hill",
        [-1_750.0, 13_750.0],
        "westbrook",
    ),
    // Westbrook - Millford.
    (
        "sp_lindenhoehe",
        "Lindenhöhe Outpost",
        "westbrook",
        [-5_500.0, 5_750.0],
        "millford_w",
    ),
    // Kesselfeld - Rail Depot.
    (
        "sp_schotterhang",
        "Schotterhang Nest",
        "kesselfeld",
        [-8_750.0, -10_500.0],
        "rail_depot",
    ),
    // Kesselfeld - Millford (two).
    (
        "sp_feldkreuz",
        "Feldkreuz Strongpoint",
        "kesselfeld",
        [-8_500.0, -4_750.0],
        "millford_w",
    ),
    (
        "sp_muehlgraben",
        "Mühlgraben Post",
        "millford",
        [-3_750.0, -2_500.0],
        "kesselfeld",
    ),
    // Allied HQ - Hollow Farm / Eastvale exits.
    (
        "sp_hasenheide",
        "Hasenheide Redoubt",
        "hollow_farm",
        [15_000.0, 4_000.0],
        "allies_hq",
    ),
    (
        "sp_pappelreihe",
        "Pappelreihe Post",
        "eastvale",
        [14_000.0, -3_500.0],
        "allies_hq",
    ),
    // Rail Depot - Eastvale (two).
    (
        "sp_rail_cutting",
        "Rail Cutting",
        "rail_depot",
        [1_250.0, -13_750.0],
        "eastvale",
    ),
    (
        "sp_rebenhang",
        "Rebenhang Post",
        "eastvale",
        [6_500.0, -11_500.0],
        "rail_depot",
    ),
    // Millford - Eastvale.
    (
        "sp_eastvale_knoll",
        "Eastvale Knoll",
        "eastvale",
        [6_500.0, -3_500.0],
        "millford_e",
    ),
    // Radar Hill - Hollow Farm (two: the climb to the summit makes the uphill leg slow).
    (
        "sp_funkerhoehe",
        "Funkerhöhe Lookout",
        "radar_hill",
        [6_500.0, 14_500.0],
        "hollow_farm",
    ),
    (
        "sp_birkenschlag",
        "Birkenschlag Post",
        "hollow_farm",
        [11_500.0, 12_000.0],
        "radar_hill",
    ),
    // Millford - Hollow Farm (two).
    (
        "sp_schleusenwacht",
        "Schleusenwacht",
        "hollow_farm",
        [5_500.0, 2_750.0],
        "millford_e",
    ),
    (
        "sp_hohlweg",
        "Hohlweg Bunker",
        "hollow_farm",
        [9_250.0, 6_250.0],
        "millford_e",
    ),
];
/// Half extents of a strongpoint's flat pad (local X along its facing).
pub(super) const STRONGPOINT_HALF: Vec2 = Vec2::new(380.0, 300.0);
/// How far a strongpoint may be nudged from its nominal point to find flat, clear ground.
const STRONGPOINT_SEARCH: f32 = 1_200.0;
/// Minimum spacing between two strongpoints.
const STRONGPOINT_SPACING: f32 = 2_000.0;

fn place_strongpoints(height: &Grid, road_clear: &Grid) -> Vec<Strongpoint> {
    let all_sites = sites();
    let mut out: Vec<Strongpoint> = Vec::new();
    for (id, name, region_id, nominal, threat_site) in STRONGPOINT_SPECS {
        let nominal = Vec2::from(nominal);
        let threat = site(threat_site).center;
        let facing = |c: Vec2| {
            let d = (threat - c).normalize_or(Vec2::X);
            d.y.atan2(d.x)
        };
        // The whole pad (plus a margin) stays strictly inside the owning territory box, so the
        // strongpoint's cabinets belong to the sector the pad visibly sits in.
        let (lo_box, hi_box) = super::territory_bounds(region_id);
        let lim = PLAYABLE_HALF - 1_400.0;
        let inside = |p: Vec2| {
            p.x > lo_box[0].max(-lim)
                && p.x < hi_box[0].min(lim)
                && p.y > lo_box[1].max(-lim)
                && p.y < hi_box[1].min(lim)
        };
        let mut best: Option<(f32, Vec2)> = None;
        let rings = (STRONGPOINT_SEARCH / 150.0) as usize;
        for ring in 0..=rings {
            let count = (ring * 6).max(1);
            for k in 0..count {
                let ang = k as f32 / count as f32 * std::f32::consts::TAU + ring as f32 * 0.37;
                let c = nominal + Vec2::new(ang.cos(), ang.sin()) * (ring as f32 * 150.0);
                let obb = Obb::new(c, STRONGPOINT_HALF + Vec2::splat(90.0), facing(c));
                let samples = obb.samples();
                if samples.iter().any(|p| {
                    !inside(*p)
                        || road_clear.sample(p.x, p.y) < 240.0
                        || (p.x - river_x(p.y)).abs() < 1_500.0
                }) {
                    continue;
                }
                if all_sites
                    .iter()
                    .any(|s| (s.center - c).length() < s.half.length() + s.falloff + 700.0)
                    || out
                        .iter()
                        .any(|o| (o.center - c).length() < STRONGPOINT_SPACING)
                {
                    continue;
                }
                let (lo, hi) = samples.iter().fold((f32::MAX, f32::MIN), |(lo, hi), p| {
                    let h = height.sample(p.x, p.y);
                    (lo.min(h), hi.max(h))
                });
                if hi - lo > 220.0 {
                    continue;
                }
                let score = ring as f32 * 150.0 + (hi - lo) * 5.0;
                if best.is_none_or(|(s, _)| score < s) {
                    best = Some((score, c));
                }
            }
        }
        let Some((_, center)) = best else {
            tracing::warn!(
                strongpoint = id,
                region = region_id,
                "iron_valley: no flat ground for strongpoint"
            );
            continue;
        };
        // Face the far end of the link (the expected threat axis).
        let to = (threat - center).normalize_or(Vec2::X);
        tracing::debug!(
            strongpoint = id,
            x = center.x,
            y = center.y,
            region = region_id,
            "iron_valley strongpoint"
        );
        out.push(Strongpoint {
            id,
            name,
            center,
            yaw: to.y.atan2(to.x),
            region_id,
        });
    }
    out
}

/// Every non-bridge river crossing / bank exit shaped into the terrain.
fn build_crossings() -> Vec<Crossing> {
    let mut out = Vec::new();
    for &(kind, y, half_len) in &RIVER_CROSSINGS {
        out.push(Crossing {
            kind,
            center: Vec2::new(river_x(y), y),
            across: river_across(y),
            half_width: half_len,
        });
    }
    for &(y, side, half_len) in &RIVER_BEACHES {
        let across = river_across(y);
        let d = river_bed_half_width(y) + 300.0;
        out.push(Crossing {
            kind: CrossingKind::Beach,
            center: Vec2::new(river_x(y), y) + across * (side * d),
            across,
            half_width: half_len * 0.5,
        });
    }
    out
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
                // Radar Hill's summit plateau is already flat; keep its natural crest height.
                SiteKind::Hill => height.sample(s.center.x, s.center.y),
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

    // 3. Roads: sample, profile from the pre-road terrain, flatten bridge spans, cut sunken
    //    lanes, grade-limit.
    let mut roads = Vec::new();
    let mut bridges = Vec::new();
    let mut shoulders = Vec::new();
    for (name, hw, ctrl) in road_specs() {
        let points = catmull_rom(&ctrl, ROAD_STEP);
        let mut heights: Vec<f32> = points.iter().map(|p| height.sample(p.x, p.y)).collect();
        for _ in 0..3 {
            box_blur(&mut heights, 8);
        }
        let (cut, shoulder, ditch) = road_profiles(name, &points);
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
            let mean = raw_mean.max(MIN_BRIDGE_DECK_Z - 3.0);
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
        for ((h, &c), &pinned) in heights.iter_mut().zip(&cut).zip(&fixed) {
            if !pinned {
                *h -= c;
            }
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
        shoulders.push(shoulder);
        roads.push(Road {
            name,
            half_width: hw,
            points,
            heights,
            ditch,
        });
    }

    // 4. Rasterise roads. Within one road every segment in reach contributes with a sharpened
    //    weight, so switchback legs and hairpins blend into a smooth slope instead of stepping
    //    at the midline; roads are then blended with each other by their shoulder weights.
    let mut road_w = Grid::filled(0.0);
    let mut road_core = Grid::filled(0.0);
    let mut road_clear = Grid::filled(8_000.0);
    let mut sum_w = vec![0.0f32; n2];
    let mut sum_wh = vec![0.0f32; n2];
    let mut ditch_drop = vec![0.0f32; n2];
    let mut acc_w = vec![0.0f32; n2];
    let mut acc_wh = vec![0.0f32; n2];
    let mut max_w = vec![0.0f32; n2];
    let mut best_d = vec![f32::INFINITY; n2];
    let mut best_ditch = vec![0.0f32; n2];
    let mut touched = Vec::new();
    for (road, shoulder) in roads.iter().zip(&shoulders) {
        let hw = road.half_width;
        let reach = hw + 48.0 + ROAD_SHOULDER + CELL;
        for (k, (pts, hts)) in road
            .points
            .windows(2)
            .zip(road.heights.windows(2))
            .enumerate()
        {
            let (a, b) = (pts[0], pts[1]);
            let (ha, hb) = (hts[0], hts[1]);
            let (sa, sb) = (shoulder[k], shoulder[k + 1]);
            let (da, db) = (road.ditch[k], road.ditch[k + 1]);
            for_each_cell_in(
                (a + b) * 0.5,
                reach + (b - a).length() * 0.5,
                |ix, iy, x, y| {
                    let (d, t) = seg_dist(Vec2::new(x, y), a, b);
                    let sh = sa + (sb - sa) * t;
                    let w = 1.0 - smoothstep(hw + 48.0, hw + 48.0 + sh, d);
                    let i = iy * GRID_N + ix;
                    if best_d[i].is_infinite() {
                        touched.push(i);
                    }
                    if d < best_d[i] {
                        best_d[i] = d;
                        best_ditch[i] = da + (db - da) * t;
                    }
                    if w > 0.0 {
                        let w4 = w * w * w * w + 1e-6;
                        acc_w[i] += w4;
                        acc_wh[i] += w4 * (ha + (hb - ha) * t);
                        max_w[i] = max_w[i].max(w);
                    }
                },
            );
        }
        for &i in &touched {
            let d = best_d[i];
            let w = max_w[i];
            if w > 0.0 && acc_w[i] > 0.0 {
                sum_w[i] += w;
                sum_wh[i] += w * acc_wh[i] / acc_w[i];
            }
            road_w.data[i] = road_w.data[i].max(w);
            let core = 1.0 - smoothstep(hw - 24.0, hw + 16.0, d);
            road_core.data[i] = road_core.data[i].max(core);
            road_clear.data[i] = road_clear.data[i].min(d - hw);
            // V-shaped drainage ditch centred 110u beyond the carriageway edge.
            let ditch = best_ditch[i] * (1.0 - smoothstep(12.0, 84.0, (d - hw - 110.0).abs()));
            ditch_drop[i] = ditch_drop[i].max(DITCH_DEPTH * ditch);
            best_d[i] = f32::INFINITY;
            best_ditch[i] = 0.0;
            acc_w[i] = 0.0;
            acc_wh[i] = 0.0;
            max_w[i] = 0.0;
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
    for ((h, &drop), &core) in height.data.iter_mut().zip(&ditch_drop).zip(&road_core.data) {
        *h -= drop * (1.0 - core);
    }
    // Re-assert HQ / objective pads over road ends (roads were graded from them).
    for pad in &big_pads {
        apply_pad(&mut height, &mut pad_w, pad, Some(&road_core));
    }

    // Restore the mountain wall's cliff band where pad falloffs (HQ plateaus) softened it.
    for (i, h) in height.data.iter_mut().enumerate() {
        let (x, y) = (grid_coord(i % GRID_N), grid_coord(i / GRID_N));
        let m = rim_wall_mask(x, y);
        if m > 0.0 {
            *h += (natural_height(x, y).max(*h) - *h) * m;
        }
    }

    // 4b. Minor strongpoints on the longest hops, each on its own flat pad.
    let strongpoints = place_strongpoints(&height, &road_clear);
    for sp in &strongpoints {
        let target = mean_height_in(&height, sp.center, STRONGPOINT_HALF, sp.yaw);
        tracing::debug!(
            id = sp.id,
            name = sp.name,
            region = sp.region_id,
            x = sp.center.x,
            y = sp.center.y,
            z = target,
            "iron_valley strongpoint pad"
        );
        let pad = Pad {
            center: sp.center,
            half: STRONGPOINT_HALF,
            yaw: sp.yaw,
            corner: 80.0,
            falloff: 380.0,
            target,
        };
        apply_pad(&mut height, &mut pad_w, &pad, Some(&road_core));
    }

    // 4c. Flat pad for the Millford watermill body behind its quay.
    {
        let (c, yaw) = watermill_site();
        let half = Vec2::new(300.0, 300.0);
        let body = c - Vec2::new(yaw.cos(), yaw.sin()) * 60.0;
        let target = mean_height_in(&height, body, half, yaw).max(FLOODPLAIN_Z + 8.0);
        let pad = Pad {
            center: body,
            half,
            yaw,
            corner: 60.0,
            falloff: 320.0,
            target,
        };
        apply_pad(&mut height, &mut pad_w, &pad, Some(&road_core));
    }

    // 5. River channel carved down to the bed (raised under fords, shelved under bridges and at
    //    footbridge landings; left open under bridges for the water volume).
    for (i, h) in height.data.iter_mut().enumerate() {
        let (t, target) = river_shape(grid_coord(i % GRID_N), grid_coord(i / GRID_N));
        if t > 0.0 {
            *h += (target - *h) * t;
        }
    }

    let mut terrain = Terrain {
        strongpoints,
        crossings: build_crossings(),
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
        compounds: Vec::new(),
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
                    let nz = self.height.normal(p.x, p.y).z;
                    if nz < worst {
                        worst = nz;
                        tracing::debug!(road = road.name, x = p.x, y = p.y, nz, "steepest road");
                    }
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
}

fn place_all_plots(t: &mut Terrain) {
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
    // Loading platform and twin railway tracks on the depot yard (rendered as world brushes).
    t.obstacles.push(depot_platform());
    t.obstacles.extend(depot_rail_tracks());
    // Capture-site compounds: Radar Hill bunker ring, Rail Depot yard, villages, farms and
    // Millford (buildings, walls and cover; see `showcase/compounds.rs`).
    super::compounds::place_compounds(t);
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
                // Field fences / haystacks must not crowd a strongpoint's sandbagged pad.
                || t.strongpoints.iter().any(|s| {
                    Obb::new(s.center, STRONGPOINT_HALF, s.yaw).overlaps(&obb, 160.0)
                })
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
