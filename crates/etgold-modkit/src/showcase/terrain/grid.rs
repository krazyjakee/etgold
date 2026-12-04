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
/// Half-extent of the playable square inside the mountain rim.
pub(in crate::showcase) const PLAYABLE_HALF: f32 = 21_120.0;

/// XY rectangle inside the mountain rim where play is allowed `(mins, maxs)`.
pub(in crate::showcase) fn playable_bounds() -> (Vec2, Vec2) {
    (Vec2::splat(-PLAYABLE_HALF), Vec2::splat(PLAYABLE_HALF))
}

/// Kind of non-bridge river crossing / bank exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::showcase) enum CrossingKind {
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
pub(in crate::showcase) struct Crossing {
    pub(in crate::showcase) kind: CrossingKind,
    pub(in crate::showcase) center: Vec2,
    /// Unit vector pointing across the river, west bank -> east bank.
    pub(in crate::showcase) across: Vec2,
    pub(in crate::showcase) half_width: f32,
}

/// Centre-line `y` of the three road bridges (south road, highway, north road). Bridge spans keep
/// tight uniform abutments and a walkable towpath ledge under the deck on both banks.
pub(in crate::showcase) const BRIDGE_YS: [f32; 3] = [-12_000.0, 0.0, 12_000.0];
/// Gravel bar crest under a ford: wadeable, `RIVER_WATER_Z - FORD_Z = 26u` of water.
pub(in crate::showcase) const FORD_Z: f32 = RIVER_WATER_Z - 26.0;
/// Towpath ledge under every road bridge (`10u` above the water, ~100u clear under the deck).
pub(in crate::showcase) const TOWPATH_Z: f32 = RIVER_WATER_Z + 10.0;
/// Footbridge landing terraces on both banks (deck of a ~600u trestle span sits on them).
pub(in crate::showcase) const FOOTBRIDGE_LANDING_Z: f32 = RIVER_WATER_Z + 64.0;
/// Lowest allowed road bridge deck top (keeps the towpath passable under the deck).
pub(super) const MIN_BRIDGE_DECK_Z: f32 = RIVER_WATER_Z + 150.0;
/// Along-river half length of the flat towpath ledge under a bridge before it ramps up.
const TOWPATH_FLAT_HALF: f32 = 430.0;
/// Towpath ramp grade (rise / run) from the ledge up to the bank top.
const TOWPATH_RAMP_GRADE: f32 = 0.32;

/// Walkable pebble beach / bank exit graded into one bank of the river: `(y_center, side,
/// half_len)` where `side` is `-1.0` (west bank) or `+1.0` (east bank). Together with the
/// two-sided [`RIVER_CROSSINGS`] they put a walkable exit on each bank at least every ~2,400u along
/// the playable river (bridges at [`BRIDGE_YS`] add towpath ramps), so swimmers can always get out.
pub(in crate::showcase) const RIVER_BEACHES: [(f32, f32, f32); 34] = [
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
pub(in crate::showcase) const RIVER_CROSSINGS: [(CrossingKind, f32, f32); 7] = [
    (CrossingKind::WreckedRailBridge, -17_000.0, 300.0),
    (CrossingKind::Ford, -9_000.0, 340.0),
    (CrossingKind::Footbridge, -7_000.0, 150.0),
    (CrossingKind::Weir, -5_000.0, 260.0),
    (CrossingKind::Ford, 5_000.0, 360.0),
    (CrossingKind::Footbridge, 7_000.0, 150.0),
    (CrossingKind::Ford, 17_100.0, 340.0),
];

/// Meandering river centre line `x(y)` (flows south through the middle of the valley).
pub(in crate::showcase) fn river_x(y: f32) -> f32 {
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
pub(in crate::showcase) fn watermill_site() -> (Vec2, f32) {
    let y = WATERMILL_Y;
    let across = river_across(y);
    let d = river_bed_half_width(y) + 50.0 + WATERMILL_SETBACK;
    let center = Vec2::new(river_x(y), y) + across * (WATERMILL_SIDE * d);
    let face = across * -WATERMILL_SIDE;
    (center, face.y.atan2(face.x))
}

/// Unit vector across the river at `y`, pointing from the west bank to the east bank.
pub(in crate::showcase) fn river_across(y: f32) -> Vec2 {
    let dxdy = (river_x(y + 64.0) - river_x(y - 64.0)) / 128.0;
    Vec2::new(1.0, -dxdy).normalize_or(Vec2::X)
}

#[inline]
pub(in crate::showcase) fn river_bed_half_width(y: f32) -> f32 {
    240.0 + 45.0 * (y / 1_700.0).sin()
}

/// Along-river window weight: `1` within `core` of `yc`, `0` beyond `half_len`.
#[inline]
fn along_window(y: f32, yc: f32, half_len: f32, core: f32) -> f32 {
    1.0 - smoothstep(core, half_len.max(core + 1.0), (y - yc).abs())
}

/// Bank-exit weight in `[0, 1]` at world `(x, y)` on the side of the river containing `x`: one
/// for the beaches, fords, weirs and the wrecked rail bridge (graded walkable banks).
pub(in crate::showcase) fn river_beach_weight(x: f32, y: f32) -> f32 {
    let dx = x - river_x(y);
    let side = if dx >= 0.0 { 1.0 } else { -1.0 };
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
pub(in crate::showcase) fn river_shape(x: f32, y: f32) -> (f32, f32) {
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
pub(in crate::showcase) fn river_carve_weight(x: f32, y: f32) -> f32 {
    river_shape(x, y).0
}

/// Every non-bridge river crossing / bank exit shaped into the terrain.
pub(super) fn build_crossings() -> Vec<Crossing> {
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

/// Designed hills. The two halves deliberately differ: the Axis (west) side has Westbrook's craggy
/// bluff, the long Iron Ridge and Hill 214 over an open Kesselfeld plain; the Allied (east) side
/// has Hollow Farm sunk in a ring of knolls, Eastvale's bluff and broken knolls south of the
/// highway.
const HILLS: [Hill; 15] = [
    Hill {
        c: Vec2::new(-7_000.0, -18_200.0),
        r: 3_400.0,
        h: 660.0,
    },
    Hill {
        c: Vec2::new(-14_600.0, 10_600.0),
        r: 3_000.0,
        h: 700.0,
    },
    Hill {
        c: Vec2::new(-8_000.0, -9_800.0),
        r: 1_900.0,
        h: 190.0,
    },
    Hill {
        c: Vec2::new(-6_400.0, 4_600.0),
        r: 2_300.0,
        h: 300.0,
    },
    Hill {
        c: Vec2::new(-16_400.0, -11_600.0),
        r: 2_800.0,
        h: 460.0,
    },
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
    Hill {
        c: Vec2::new(14_600.0, -11_200.0),
        r: 3_000.0,
        h: 620.0,
    },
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
    Hill {
        c: Vec2::new(9_600.0, 18_400.0),
        r: 3_200.0,
        h: 560.0,
    },
    Hill {
        c: Vec2::new(8_400.0, -18_400.0),
        r: 3_000.0,
        h: 520.0,
    },
    Hill {
        c: Vec2::new(-6_000.0, 15_600.0),
        r: 2_400.0,
        h: 380.0,
    },
];

const RIDGES: [Ridge; 6] = [
    Ridge {
        a: Vec2::new(-16_200.0, 3_500.0),
        b: Vec2::new(-7_800.0, 2_500.0),
        w: 1_400.0,
        h: 440.0,
    },
    Ridge {
        a: Vec2::new(-15_400.0, -3_700.0),
        b: Vec2::new(-11_200.0, -3_000.0),
        w: 1_100.0,
        h: 260.0,
    },
    Ridge {
        a: Vec2::new(15_800.0, -3_300.0),
        b: Vec2::new(8_000.0, -2_300.0),
        w: 1_400.0,
        h: 420.0,
    },
    Ridge {
        a: Vec2::new(15_000.0, 3_100.0),
        b: Vec2::new(11_200.0, 2_600.0),
        w: 1_000.0,
        h: 230.0,
    },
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

/// Radar Hill summit centre (east of the northern river reach).
pub(super) const RADAR_HILL_CENTER: Vec2 = Vec2::new(2_700.0, 15_000.0);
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

pub(super) fn seg_dist(p: Vec2, a: Vec2, b: Vec2) -> (f32, f32) {
    let ab = b - a;
    let len2 = ab.length_squared().max(1e-6);
    let t = ((p - a).dot(ab) / len2).clamp(0.0, 1.0);
    ((p - (a + ab * t)).length(), t)
}

/// Radar Hill landmark relief added on top of the valley floor: a broad flat summit plateau,
/// sheer cliffs on the north and east faces, craggy terraces stepping down the west face to the
/// river, a walkable south face, and a south-east spur carrying the switchback track.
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
    // Craggy flanks (never on the plateau, softer on the walkable south face). Keep ridged
    // wavelengths well above the 64u heightfield Nyquist limit so the flanks form multi-cell rock
    // ribs instead of single-vertex triangular spikes.
    let flank = smoothstep(r0 + 40.0, r0 + 360.0, d) * smoothstep(0.0, 0.2, base);
    let crag = ridged(x / 1_100.0, y / 1_100.0, 3, 29) - 0.45
        + 0.35 * (ridged(x / 680.0, y / 680.0, 2, 30) - 0.45);
    h += crag * flank * (70.0 + 170.0 * (cliff + terr).min(1.0)) * smoothstep(0.03, 0.2, base);
    // Keep the river corridor carved cleanly below the west terraces.
    h * smoothstep(560.0, 1_050.0, d_r)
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
pub(super) fn rim_wall_mask(x: f32, y: f32) -> f32 {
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
