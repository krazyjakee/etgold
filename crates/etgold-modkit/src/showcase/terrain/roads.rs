use glam::Vec2;

use super::grid::{
    BRIDGE_YS, CELL, GRID_N, Grid, MIN_BRIDGE_DECK_Z, RADAR_HILL_CENTER, RIVER_BED_Z,
    for_each_cell_in, river_carve_weight, river_x, seg_dist,
};
use super::settlements::{HQ_X, site};
use crate::noise::smoothstep;

/// Arc-length spacing of sampled road centre lines.
pub(super) const ROAD_STEP: f32 = 64.0;
/// Maximum road grade (rise / run): normal.z >= 0.989 along every road.
const MAX_GRADE: f32 = 0.15;
/// Width of the blend from road surface back to natural terrain.
const ROAD_SHOULDER: f32 = 420.0;

/// Sampled, graded road.
#[derive(Debug, Clone)]
pub(in crate::showcase) struct Road {
    pub(in crate::showcase) name: &'static str,
    pub(in crate::showcase) half_width: f32,
    pub(in crate::showcase) points: Vec<Vec2>,
    pub(in crate::showcase) heights: Vec<f32>,
    /// Roadside ditch weight per sample (`0..1`).
    pub(in crate::showcase) ditch: Vec<f32>,
}

impl Road {
    /// Unit tangent at sample `i`.
    pub(in crate::showcase) fn tangent(&self, i: usize) -> Vec2 {
        let n = self.points.len();
        let a = self.points[i.saturating_sub(1)];
        let b = self.points[(i + 1).min(n - 1)];
        (b - a).try_normalize().unwrap_or(Vec2::X)
    }

    /// Index of the sample closest to `p`.
    pub(in crate::showcase) fn closest(&self, p: Vec2) -> usize {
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
pub(in crate::showcase) struct Bridge {
    pub(in crate::showcase) a: Vec2,
    pub(in crate::showcase) b: Vec2,
    pub(in crate::showcase) deck_top: f32,
    pub(in crate::showcase) half_width: f32,
    pub(in crate::showcase) pier: Vec2,
    pub(in crate::showcase) bed_z: f32,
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
            // Radar Hill's south-east spur, turning on a hairpin and climbing the spur crest to
            // the summit compound gate (grade <= 15%).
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

pub(super) fn synthesize_roads_and_bridges(
    height: &Grid,
) -> (Vec<Road>, Vec<Bridge>, Vec<Vec<f32>>) {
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
    (roads, bridges, shoulders)
}

pub(super) fn rasterize_roads(
    roads: &[Road],
    shoulders: &[Vec<f32>],
    height: &mut Grid,
) -> (Grid, Grid, Grid) {
    // Within one road every segment in reach contributes with a sharpened weight, so switchback
    // legs and hairpins blend into a smooth slope instead of stepping at the midline; roads are
    // then blended with each other by their shoulder weights.
    let n2 = GRID_N * GRID_N;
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
    for (road, shoulder) in roads.iter().zip(shoulders) {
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
    (road_w, road_core, road_clear)
}
