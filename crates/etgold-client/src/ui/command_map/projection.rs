//! World XY → screen projection for one map view, rotation and UV clipping.

use bevy::prelude::*;
use glam::Vec2;

use super::MapCoords;

/// World XY → screen pixels for one map view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MapProjection {
    /// Screen position of [`Self::center_world`].
    pub center_px: Vec2,
    /// World point drawn at the view centre.
    pub center_world: Vec2,
    /// Signed screen pixels per world unit along world X / Y (Y is negative for north-up).
    pub scale: Vec2,
    /// Screen rotation in radians (positive = clockwise on a y-down screen).
    pub rotation: f32,
}

impl MapProjection {
    /// The whole map stretched onto `min..min + size` (`CG_DrawMap` without a scissor).
    #[must_use]
    pub fn full_map(coords: &MapCoords, min: Vec2, size: Vec2) -> Self {
        Self {
            center_px: min + size * 0.5,
            center_world: (coords.mins + coords.maxs) * 0.5,
            scale: size / (coords.maxs - coords.mins),
            rotation: 0.0,
        }
    }

    /// `CG_DrawAutoMap`: centred on `player`, `hypot(w, h) * zoom` pixels per map width, rotated
    /// so the view yaw points up unless `north_up`.
    #[must_use]
    pub fn automap(
        coords: &MapCoords,
        center_px: Vec2,
        size: Vec2,
        player: Vec2,
        zoom: f32,
        yaw_deg: f32,
        north_up: bool,
    ) -> Self {
        let px_per_map = size.length() * zoom;
        Self {
            center_px,
            center_world: player,
            scale: Vec2::splat(px_per_map) / (coords.maxs - coords.mins),
            rotation: if north_up {
                0.0
            } else {
                compass_rotation_deg(yaw_deg).to_radians()
            },
        }
    }

    /// World XY → screen pixel.
    #[must_use]
    pub fn world_to_screen(&self, p: Vec2) -> Vec2 {
        self.center_px
            + rotate(
                self.world_dir_to_screen_unrotated(p - self.center_world),
                self.rotation,
            )
    }

    /// Screen pixel → world XY.
    #[must_use]
    pub fn screen_to_world(&self, px: Vec2) -> Vec2 {
        let s = rotate(px - self.center_px, -self.rotation);
        self.center_world + s / self.scale
    }

    /// Screen-space direction (not normalized) of a world-space direction.
    #[must_use]
    pub fn world_dir_to_screen(&self, d: Vec2) -> Vec2 {
        rotate(self.world_dir_to_screen_unrotated(d), self.rotation)
    }

    fn world_dir_to_screen_unrotated(&self, d: Vec2) -> Vec2 {
        d * self.scale
    }
}

/// Map rotation for a rotating compass: `yaw - 90` (`CG_RotateMapEntCoordinatePoint`).
#[must_use]
pub fn compass_rotation_deg(yaw_deg: f32) -> f32 {
    yaw_deg - 90.0
}

/// Rotates a y-down screen vector clockwise by `rad`.
#[must_use]
pub fn rotate(v: Vec2, rad: f32) -> Vec2 {
    let (s, c) = rad.sin_cos();
    Vec2::new(v.x * c - v.y * s, v.x * s + v.y * c)
}

/// Sutherland–Hodgman clip of a convex `(screen, uv)` polygon to `0 <= u, v <= 1`, so the map
/// image is never smeared outside its own extent. The result lands in `out`; `tmp` is ping-pong
/// scratch (no per-call allocation once both have grown).
pub fn clip_to_unit_uv_into(
    poly: &[(Vec2, Vec2)],
    out: &mut Vec<(Vec2, Vec2)>,
    tmp: &mut Vec<(Vec2, Vec2)>,
) {
    let planes: [(usize, f32, bool); 4] = [
        (0, 0.0, true),
        (0, 1.0, false),
        (1, 0.0, true),
        (1, 1.0, false),
    ];
    out.clear();
    out.extend_from_slice(poly);
    for (axis, bound, keep_greater) in planes {
        let inside = |uv: Vec2| {
            if keep_greater {
                uv[axis] >= bound
            } else {
                uv[axis] <= bound
            }
        };
        std::mem::swap(out, tmp);
        out.clear();
        let input = &*tmp;
        let n = input.len();
        for i in 0..n {
            let cur = input[i];
            let prev = input[(i + n - 1) % n];
            let (ci, pi) = (inside(cur.1), inside(prev.1));
            if ci != pi {
                let t = (bound - prev.1[axis]) / (cur.1[axis] - prev.1[axis]);
                out.push((prev.0.lerp(cur.0, t), prev.1.lerp(cur.1, t)));
            }
            if ci {
                out.push(cur);
            }
        }
        if out.is_empty() {
            break;
        }
    }
}

/// Convex screen-space clip region (the map view outline) as inward-facing half-planes, used to
/// clip map overlays such as territory footprints and links to the compass shape (#90).
///
/// Points exactly on an edge count as inside; every predicate shares that rule, so a polygon whose
/// vertices all pass [`Self::contains`] comes back from [`Self::clip_polygon_into`] unchanged.
#[derive(Debug, Clone, PartialEq)]
pub struct ConvexClip {
    /// `(point on the edge, unit inward normal)` per outline edge.
    planes: Vec<(Vec2, Vec2)>,
}

impl ConvexClip {
    /// Builds the clip region of the convex `outline` (either winding), with the inward side
    /// picked as the side holding `interior`. Repeated vertices are skipped. Returns `None` for
    /// non-finite input, fewer than three distinct edges, or when `interior` is not strictly
    /// inside every edge (degenerate / zero-area outline).
    #[must_use]
    pub fn from_convex_polygon(outline: &[Vec2], interior: Vec2) -> Option<Self> {
        if !interior.is_finite() || outline.iter().any(|p| !p.is_finite()) {
            return None;
        }
        let n = outline.len();
        let mut planes = Vec::with_capacity(n);
        for i in 0..n {
            let (a, b) = (outline[i], outline[(i + 1) % n]);
            let edge = b - a;
            let len = edge.length();
            if len <= 1e-6 {
                continue;
            }
            let mut normal = Vec2::new(-edge.y, edge.x) / len;
            let side = (interior - a).dot(normal);
            if side.abs() <= 1e-6 {
                return None;
            }
            if side < 0.0 {
                normal = -normal;
            }
            planes.push((a, normal));
        }
        (planes.len() >= 3).then_some(Self { planes })
    }

    /// Whether `p` lies inside (or on the boundary of) the region.
    #[must_use]
    pub fn contains(&self, p: Vec2) -> bool {
        self.planes.iter().all(|&(o, n)| (p - o).dot(n) >= 0.0)
    }

    /// Sutherland–Hodgman clip of the convex polygon `poly` to the region. The result lands in
    /// `out` (fewer than three points = nothing visible); `tmp` is ping-pong scratch.
    pub fn clip_polygon_into(&self, poly: &[Vec2], out: &mut Vec<Vec2>, tmp: &mut Vec<Vec2>) {
        out.clear();
        if poly.iter().any(|p| !p.is_finite()) {
            return;
        }
        out.extend_from_slice(poly);
        for &(o, nrm) in &self.planes {
            if out.is_empty() {
                break;
            }
            std::mem::swap(out, tmp);
            out.clear();
            let input = &*tmp;
            let n = input.len();
            for i in 0..n {
                let cur = input[i];
                let prev = input[(i + n - 1) % n];
                let (dc, dp) = ((cur - o).dot(nrm), (prev - o).dot(nrm));
                let (ci, pi) = (dc >= 0.0, dp >= 0.0);
                if ci != pi {
                    out.push(prev.lerp(cur, dp / (dp - dc)));
                }
                if ci {
                    out.push(cur);
                }
            }
        }
    }

    /// Cyrus–Beck clip of segment `a → b`: the visible parameter range `(t0, t1)` with
    /// `0 <= t0 <= t1 <= 1` (`a.lerp(b, t)`), or `None` when no part is inside. Unclipped ends
    /// keep exactly `0.0` / `1.0`.
    #[must_use]
    pub fn clip_segment(&self, a: Vec2, b: Vec2) -> Option<(f32, f32)> {
        if !a.is_finite() || !b.is_finite() {
            return None;
        }
        let (mut t0, mut t1) = (0.0_f32, 1.0_f32);
        for &(o, n) in &self.planes {
            let (da, db) = ((a - o).dot(n), (b - o).dot(n));
            match (da >= 0.0, db >= 0.0) {
                (true, true) => {}
                (false, false) => return None,
                (false, true) => t0 = t0.max(da / (da - db)),
                (true, false) => t1 = t1.min(da / (da - db)),
            }
            if t0 > t1 {
                return None;
            }
        }
        Some((t0, t1))
    }
}

/// Spawn flag hit test (`CG_CommandCentreSpawnPointClick`): first flag whose `half`-sized box
/// contains `click`.
#[must_use]
pub fn hit_spawn(flags: &[(u8, Vec2)], click: Vec2, half: f32) -> Option<u8> {
    flags
        .iter()
        .find(|(_, p)| (click - *p).abs().max_element() <= half)
        .map(|(id, _)| *id)
}


#[cfg(test)]
mod clip_tests {
    use super::*;

    fn square(min: f32, max: f32) -> Vec<Vec2> {
        vec![
            Vec2::new(min, min),
            Vec2::new(max, min),
            Vec2::new(max, max),
            Vec2::new(min, max),
        ]
    }

    fn ngon(center: Vec2, radius: f32, n: usize) -> Vec<Vec2> {
        (0..n)
            .map(|i| {
                let a = i as f32 / n as f32 * std::f32::consts::TAU;
                center + Vec2::new(a.cos(), a.sin()) * radius
            })
            .collect()
    }

    fn area(poly: &[Vec2]) -> f32 {
        let mut twice = 0.0_f32;
        for (i, p) in poly.iter().enumerate() {
            twice += p.perp_dot(poly[(i + 1) % poly.len()]);
        }
        twice.abs() * 0.5
    }

    fn clip_poly(clip: &ConvexClip, poly: &[Vec2]) -> Vec<Vec2> {
        let (mut out, mut tmp) = (Vec::new(), Vec::new());
        clip.clip_polygon_into(poly, &mut out, &mut tmp);
        out
    }

    /// Square compass `0..100` on both axes.
    fn rect_clip() -> ConvexClip {
        ConvexClip::from_convex_polygon(&square(0.0, 100.0), Vec2::splat(50.0)).unwrap()
    }

    #[test]
    fn convex_clip_rejects_degenerate_outlines() {
        let c = Vec2::splat(5.0);
        let sq = square(0.0, 10.0);
        assert!(ConvexClip::from_convex_polygon(&[], c).is_none());
        assert!(ConvexClip::from_convex_polygon(&sq[..2], c).is_none());
        // Zero-size rect (radius-0 compass): every edge collapses onto the interior point.
        assert!(ConvexClip::from_convex_polygon(&square(5.0, 5.0), c).is_none());
        assert!(ConvexClip::from_convex_polygon(&sq, Vec2::NAN).is_none());
        let mut nan = sq.clone();
        nan[2] = Vec2::new(f32::NAN, 1.0);
        assert!(ConvexClip::from_convex_polygon(&nan, c).is_none());
        // Interior point on an edge line.
        let on_edge = Vec2::new(0.0, 5.0);
        assert!(ConvexClip::from_convex_polygon(&sq, on_edge).is_none());
    }

    #[test]
    fn convex_clip_keeps_fully_inside_polygon_unchanged() {
        let clip = rect_clip();
        let poly = square(10.0, 40.0);
        assert!(poly.iter().all(|&p| clip.contains(p)));
        assert_eq!(clip_poly(&clip, &poly), poly);
        // Boundary points count as inside.
        assert!(clip.contains(Vec2::new(0.0, 100.0)));
        assert!(!clip.contains(Vec2::new(-0.01, 50.0)));
    }

    #[test]
    fn convex_clip_cuts_oversized_rotated_region_to_rect() {
        // A region footprint far larger than the minimap, rotated 30 degrees around the view.
        let clip = rect_clip();
        let mid = Vec2::splat(50.0);
        let angle = 30_f32.to_radians();
        let region: Vec<Vec2> = square(-400.0, 400.0)
            .into_iter()
            .map(|p| mid + rotate(p, angle))
            .collect();
        let out = clip_poly(&clip, &region);
        assert!(out.len() >= 3);
        let within = |p: Vec2| p.min_element() >= -1e-3 && p.max_element() <= 100.001;
        for p in &out {
            assert!(within(*p), "{p} escapes the square compass");
        }
        assert!((area(&out) - 100.0 * 100.0).abs() < 1.0);
        // Partially overlapping: only the overlap survives.
        let half = clip_poly(&clip, &square(50.0, 300.0));
        assert!((area(&half) - 50.0 * 50.0).abs() < 1e-2);
        // Entirely outside: nothing.
        assert!(clip_poly(&clip, &square(200.0, 300.0)).len() < 3);
        // Non-finite input never panics and draws nothing.
        assert!(clip_poly(&clip, &[Vec2::NAN, Vec2::ONE, Vec2::X]).is_empty());
    }

    #[test]
    fn convex_clip_cuts_region_to_round_compass_either_winding() {
        let centre = Vec2::new(200.0, 120.0);
        let radius = 50.0;
        let disc = std::f32::consts::PI * radius * radius;
        let outline = ngon(centre, radius, 64);
        let reversed: Vec<Vec2> = outline.iter().rev().copied().collect();
        // ~360 px region (Iron Valley scale) whose corner pokes into the compass.
        let offset = centre + Vec2::splat(150.0);
        let region: Vec<Vec2> = square(-180.0, 180.0)
            .into_iter()
            .map(|p| offset + rotate(p, 0.4))
            .collect();
        for outline in [outline, reversed] {
            let clip = ConvexClip::from_convex_polygon(&outline, centre).unwrap();
            let out = clip_poly(&clip, &region);
            assert!(out.len() >= 3);
            for p in &out {
                let r = p.distance(centre);
                assert!(r <= radius + 1e-3, "{p} escapes the compass");
            }
            // A region covering the whole compass clips to the compass outline itself.
            let cover = clip_poly(&clip, &square(-1e4, 1e4));
            assert!((area(&cover) - disc).abs() < disc * 0.01);
        }
    }

    #[test]
    fn convex_clip_segment_ranges() {
        let clip = rect_clip();
        // Fully inside keeps exact endpoints.
        let inside = clip.clip_segment(Vec2::splat(10.0), Vec2::splat(90.0));
        assert_eq!(inside, Some((0.0, 1.0)));
        // One end outside: clipped on the boundary.
        let (a, b) = (Vec2::new(50.0, 50.0), Vec2::new(250.0, 50.0));
        let (t0, t1) = clip.clip_segment(a, b).unwrap();
        assert_eq!(t0, 0.0);
        assert!((a.lerp(b, t1).x - 100.0).abs() < 1e-3);
        // Both ends outside but the link crosses the view (two off-compass regions).
        let (a, b) = (Vec2::new(-100.0, 50.0), Vec2::new(300.0, 50.0));
        let (t0, t1) = clip.clip_segment(a, b).unwrap();
        assert!(a.lerp(b, t0).x.abs() < 1e-3);
        assert!((a.lerp(b, t1).x - 100.0).abs() < 1e-3);
        // Entirely outside / missing the view.
        let (a, b) = (Vec2::new(-10.0, -5.0), Vec2::new(-1.0, 200.0));
        assert_eq!(clip.clip_segment(a, b), None);
        let (a, b) = (Vec2::new(-50.0, 60.0), Vec2::new(60.0, 170.0));
        assert_eq!(clip.clip_segment(a, b), None);
        // Degenerate and non-finite segments.
        let p = Vec2::splat(5.0);
        assert_eq!(clip.clip_segment(p, p), Some((0.0, 1.0)));
        assert_eq!(clip.clip_segment(-p, -p), None);
        assert_eq!(clip.clip_segment(Vec2::NAN, Vec2::ONE), None);
        assert_eq!(clip.clip_segment(Vec2::ONE, Vec2::INFINITY), None);

        // Round compass: chord endpoints land on the rim.
        let rim = ngon(Vec2::ZERO, 50.0, 64);
        let round = ConvexClip::from_convex_polygon(&rim, Vec2::ZERO).unwrap();
        let (a, b) = (Vec2::new(-500.0, 10.0), Vec2::new(500.0, 10.0));
        let (t0, t1) = round.clip_segment(a, b).unwrap();
        for p in [a.lerp(b, t0), a.lerp(b, t1)] {
            let r = p.length();
            assert!((49.0..=50.001).contains(&r), "{p} off the rim");
        }
    }
}
