use glam::Vec2;

use super::grid::{
    CELL, GRID_N, Grid, RADAR_HILL_CENTER, RIVER_BED_Z, RIVER_WATER_Z, for_each_cell_in,
    river_carve_weight, river_x, seg_dist,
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

pub(super) fn synthesize_roads_and_bridges(height: &Grid) -> (Vec<Road>, Vec<Bridge>) {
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
    (roads, bridges)
}

pub(super) fn rasterize_roads(roads: &[Road], height: &mut Grid) -> (Grid, Grid, Grid) {
    let n2 = GRID_N * GRID_N;
    let mut road_w = Grid::filled(0.0);
    let mut road_core = Grid::filled(0.0);
    let mut road_clear = Grid::filled(8_000.0);
    let mut sum_w = vec![0.0f32; n2];
    let mut sum_wh = vec![0.0f32; n2];
    let mut best_d = vec![f32::INFINITY; n2];
    let mut best_h = vec![0.0f32; n2];
    let mut touched = Vec::new();
    for road in roads {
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
    (road_w, road_core, road_clear)
}
