use glam::Vec2;

use super::super::props::PropKind;
use super::super::stock;
use super::super::terrain::{
    Household, Obb, Plot, RIVER_CLEARANCE, Terrain, river_carve_weight, river_x, site,
};
use super::super::{CAPTURE_SITES, IRON_VALLEY_HALF_EXTENT as HALF, territory_bounds};
use super::{Compound, CompoundSlots, Gen, Item, Piece, Wall, WallStyle};
use crate::noise::SplitMix64;

/// Local frame of a compound: `u` along the site's road, `v` across it (left).
#[derive(Debug, Clone, Copy)]
pub(super) struct Frame {
    pub(super) o: Vec2,
    pub(super) u: Vec2,
    pub(super) v: Vec2,
}

impl Frame {
    pub(super) fn at(&self, a: f32, s: f32) -> Vec2 {
        self.o + self.u * a + self.v * s
    }

    fn dir(&self, a: f32, s: f32) -> Vec2 {
        (self.u * a + self.v * s).normalize_or_zero()
    }

    fn yaw_deg(&self) -> f32 {
        self.u.y.atan2(self.u.x).to_degrees()
    }
}

/// Building front directions in the local frame.
#[derive(Debug, Clone, Copy)]
pub(super) enum Face {
    /// Front faces `-v`.
    S,
    /// Front faces `+v`.
    N,
    /// Front faces `+u`.
    E,
    /// Front faces `-u`.
    W,
}

/// Ring edges (counter-clockwise: south, east, north, west).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Edge {
    S,
    E,
    N,
    W,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drop {
    Keep,
    Gate,
    Road,
    Blocked,
}

/// Linear barrier kinds.
#[derive(Debug, Clone, Copy)]
pub(super) enum Line {
    Wall {
        height: f32,
        style: WallStyle,
        thick: f32,
    },
    Palisade,
    Fence,
    /// Bocage hedgerow (gates become `hedgerow_gap` segments).
    Hedge,
}

pub(super) struct Plan<'a> {
    t: &'a Terrain,
    id: &'static str,
    region: &'static str,
    pub(super) f: Frame,
    pub(super) capture: Vec2,
    pub(super) cluster: u32,
    pub(super) plots: Vec<Plot>,
    walls: Vec<Wall>,
    pieces: Vec<Piece>,
    feet: Vec<Obb>,
    /// Road gaps in barrier lines: `(gate centre, outward direction)`.
    road_gates: Vec<(Vec2, Vec2)>,
    run: u32,
    rng: SplitMix64,
}

impl<'a> Plan<'a> {
    /// `yard`: `0` lays the compound out on world axes; `±1` puts the inner yard on the `±v` side
    /// of a frame whose `v` points from the site centre to the most road-free side.
    pub(super) fn new(t: &'a Terrain, id: &'static str, cluster: u32, yard: f32) -> Self {
        let s = site(id);
        let (region, road_name) = CAPTURE_SITES
            .iter()
            .find(|c| c.1 == id)
            .map_or((id, "highway"), |c| (c.0, c.2));
        let o = s.center;
        let u = if yard == 0.0 {
            Vec2::X
        } else {
            // Prefer the side of the site road given by `yard`, then turn towards whichever
            // direction keeps the whole yard (r 250..900, ±500 wide) clear of every road and
            // the river.
            let road = t.road(road_name);
            let tangent = road.tangent(road.closest(o));
            let pref = tangent.perp() * yard;
            let score = |d: Vec2| -> f32 {
                let side = d.perp();
                let mut worst = f32::INFINITY;
                for r in [250.0f32, 420.0, 600.0, 780.0, 900.0] {
                    for w in [-500.0f32, -250.0, 0.0, 250.0, 500.0] {
                        let q = o + d * r + side * w;
                        let land = (q.x - river_x(q.y)).abs() >= RIVER_CLEARANCE + 40.0;
                        let c = if land {
                            t.road_clear.sample(q.x, q.y).min(600.0)
                        } else {
                            -200.0
                        };
                        worst = worst.min(c + r * 0.05);
                    }
                }
                worst + 60.0 * d.dot(pref)
            };
            let best = (0..72)
                .map(|k| Vec2::from_angle((k as f32 * 5.0).to_radians()))
                .max_by(|a, b| score(*a).total_cmp(&score(*b)))
                .unwrap_or(pref);
            // `v = u.perp()` must point at the yard (+s for yard > 0, -s for yard < 0).
            let v = best * yard.signum();
            Vec2::new(v.y, -v.x)
        };
        let seed = id.bytes().fold(0x6a09_e667_f3bc_c908u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
        });
        Self {
            t,
            id,
            region,
            f: Frame { o, u, v: u.perp() },
            capture: o,
            cluster,
            plots: Vec::new(),
            walls: Vec::new(),
            pieces: Vec::new(),
            feet: Vec::new(),
            road_gates: Vec::new(),
            run: 0,
            rng: SplitMix64::new(seed),
        }
    }

    // Validation.

    /// Point is on land: inside the map, off the river channel and its banks.
    fn land(&self, p: Vec2) -> bool {
        let lim = HALF - 3_000.0;
        p.x.abs() < lim
            && p.y.abs() < lim
            && (p.x - river_x(p.y)).abs() >= RIVER_CLEARANCE * 0.66
            && river_carve_weight(p.x, p.y) < 0.01
    }

    fn on_bridge(&self, p: Vec2, margin: f32) -> bool {
        self.t.bridges.iter().any(|b| {
            let ab = b.b - b.a;
            let tt = ((p - b.a).dot(ab) / ab.length_squared().max(1.0)).clamp(0.0, 1.0);
            (p - (b.a + ab * tt)).length() < b.half_width + margin
        })
    }

    pub(super) fn samples(obb: &Obb, n: i32) -> impl Iterator<Item = Vec2> + '_ {
        let v = obb.u.perp();
        (-n..=n).flat_map(move |iy| {
            (-n..=n).map(move |ix| {
                obb.c
                    + obb.u * (obb.half.x * ix as f32 / n as f32)
                    + v * (obb.half.y * iy as f32 / n as f32)
            })
        })
    }

    fn any_plot(&self, obb: &Obb, margin_other: f32, margin_own: f32) -> bool {
        self.t
            .plots
            .iter()
            .any(|p| p.obb().overlaps(obb, margin_other))
            || self.plots.iter().any(|p| p.obb().overlaps(obb, margin_own))
    }

    // Buildings.

    pub(super) fn dwelling(
        &mut self,
        kind: PropKind,
        a: f32,
        s: f32,
        face: Face,
        household: Household,
    ) {
        if self.building(kind, a, s, face)
            && let Some(plot) = self.plots.last_mut()
        {
            plot.household = Some(household);
        }
    }

    /// Place a building at local `(a, s)` with its front facing `face`, nudging it outward
    /// (away from the road) when the exact spot is blocked.
    pub(super) fn building(&mut self, kind: PropKind, a: f32, s: f32, face: Face) -> bool {
        let (da, ds) = match face {
            Face::S => (0.0, -1.0),
            Face::N => (0.0, 1.0),
            Face::E => (1.0, 0.0),
            Face::W => (-1.0, 0.0),
        };
        let d = self.f.dir(da, ds);
        self.building_yaw(kind, a, s, d.x.atan2(-d.y))
    }

    /// Place a building at local `(a, s)` with world yaw `yaw` (radians), searching outward in
    /// growing rings (first away from the site centre) when the exact spot is blocked.
    fn building_yaw(&mut self, kind: PropKind, a: f32, s: f32, yaw: f32) -> bool {
        let base = self.f.at(a, s);
        let away = (base - self.f.o).normalize_or(self.f.v);
        let mut tries = vec![base];
        for r in [80.0f32, 160.0, 240.0, 330.0, 420.0] {
            for k in 0..8 {
                let ang = k as f32 * std::f32::consts::FRAC_PI_4;
                tries.push(base + Vec2::from_angle(ang).rotate(away) * r);
            }
        }
        for c in tries {
            let obb = Obb::new(c, kind.half_footprint(), yaw);
            if self.building_ok(&obb) {
                self.plots.push(Plot {
                    household: None,
                    kind,
                    center: c,
                    yaw_deg: yaw.to_degrees(),
                    z: 0.0,
                    cluster: self.cluster,
                });
                return true;
            }
        }
        let why = self.building_why(&Obb::new(base, kind.half_footprint(), yaw));
        tracing::debug!(
            site = self.id,
            ?kind,
            a,
            s,
            ?why,
            "compound building skipped"
        );
        false
    }

    fn building_ok(&self, obb: &Obb) -> bool {
        self.building_why(obb).is_none()
    }

    /// Why a building footprint is rejected (`None` = fits).
    fn building_why(&self, obb: &Obb) -> Option<&'static str> {
        let t = self.t;
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for p in Self::samples(obb, 2) {
            if !self.land(p) {
                return Some("river");
            }
            if t.road_clear.sample(p.x, p.y) < 40.0 {
                return Some("road");
            }
            let h = t.height.sample(p.x, p.y);
            lo = lo.min(h);
            hi = hi.max(h);
        }
        if hi - lo > 220.0 {
            return Some("slope");
        }
        if t.bridges.iter().any(|b| {
            let mid = (b.a + b.b) * 0.5;
            (obb.c - mid).length() < (b.b - b.a).length() * 0.5 + obb.half.length() + 160.0
        }) {
            return Some("bridge");
        }
        if self.t.plots.iter().any(|p| p.obb().overlaps(obb, 64.0)) {
            return Some("other plot");
        }
        if self.plots.iter().any(|p| p.obb().overlaps(obb, 24.0)) {
            return Some("own plot");
        }
        if t.obstacles.iter().any(|o| o.overlaps(obb, 16.0)) {
            return Some("obstacle");
        }
        None
    }

    /// Fixed-offset structure (world-axis compounds), skipped when a road or plot moved onto it.
    pub(super) fn fixed(&mut self, kind: PropKind, dx: f32, dy: f32, yaw_deg: f32) -> bool {
        for (nx, ny) in [
            (0.0, 0.0),
            (0.0, 96.0),
            (0.0, -96.0),
            (96.0, 0.0),
            (-96.0, 0.0),
        ] {
            let c = self.f.o + Vec2::new(dx + nx, dy + ny);
            let obb = Obb::new(c, kind.half_footprint(), yaw_deg.to_radians());
            let road_ok = Self::samples(&obb, 2)
                .all(|q| self.land(q) && self.t.road_clear.sample(q.x, q.y) >= 24.0);
            if road_ok && !self.any_plot(&obb, 16.0, 16.0) {
                self.plots.push(Plot {
                    household: None,
                    kind,
                    center: c,
                    yaw_deg,
                    z: 0.0,
                    cluster: self.cluster,
                });
                return true;
            }
        }
        tracing::debug!(site = self.id, ?kind, dx, dy, "compound structure skipped");
        false
    }

    // Barriers.

    /// Barrier from local `(a0, s0)` to `(a1, s1)`; `gaps` are `(t in 0..1, width)`. Chunks over
    /// roads become vehicle gates, chunks over buildings let the building close the line.
    pub(super) fn line(
        &mut self,
        a0: f32,
        s0: f32,
        a1: f32,
        s1: f32,
        kind: Line,
        gaps: &[(f32, f32)],
    ) {
        let p0 = self.f.at(a0, s0);
        let p1 = self.f.at(a1, s1);
        let len = (p1 - p0).length();
        if len < 32.0 {
            return;
        }
        let dir = (p1 - p0) / len;
        let yaw = dir.y.atan2(dir.x);
        let (step, thick) = match kind {
            Line::Wall { thick, .. } => (192.0, thick),
            Line::Palisade => (192.0, 24.0),
            Line::Fence => (192.0, 16.0),
            Line::Hedge => (512.0, 96.0),
        };
        let n = (len / step).ceil().max(1.0) as usize;
        let seg = len / n as f32;
        let reasons: Vec<Drop> = (0..n)
            .map(|i| {
                let (s0, s1) = (i as f32 * seg, (i + 1) as f32 * seg);
                let mid = p0 + dir * (s0 + s1) * 0.5;
                let obb = Obb::new(mid, Vec2::new(seg * 0.5, thick * 0.5), yaw);
                let pts: Vec<Vec2> = (0..=4)
                    .map(|k| p0 + dir * (s0 + (s1 - s0) * k as f32 / 4.0))
                    .collect();
                if pts
                    .iter()
                    .any(|p| self.t.road_clear.sample(p.x, p.y) < 14.0 || self.on_bridge(*p, 64.0))
                {
                    return Drop::Road;
                }
                if pts.iter().any(|p| !self.land(*p)) {
                    tracing::trace!(site = self.id, "line chunk on river");
                    return Drop::Blocked;
                }
                if self.any_plot(&obb, 4.0, 4.0) {
                    tracing::trace!(site = self.id, "line chunk on plot");
                    return Drop::Blocked;
                }
                if self.t.obstacles.iter().any(|o| o.overlaps(&obb, 4.0))
                    || self.feet.iter().any(|o| o.overlaps(&obb, 2.0))
                {
                    tracing::trace!(site = self.id, "line chunk on obstacle");
                    return Drop::Blocked;
                }
                if gaps.iter().any(|&(gt, w)| {
                    let c = gt * len;
                    s0 < c + w * 0.5 && s1 > c - w * 0.5
                }) {
                    return Drop::Gate;
                }
                Drop::Keep
            })
            .collect();
        tracing::debug!(
            site = self.id,
            a0, s0, a1, s1,
            reasons = ?reasons.iter().map(|r| match r { Drop::Keep => 'K', Drop::Gate => 'G', Drop::Road => 'R', Drop::Blocked => 'B' }).collect::<String>(),
            "compound line"
        );
        // Road gaps -> remembered as vehicle gates (for MG nests).
        let mut i = 0;
        while i < n {
            if reasons[i] == Drop::Road {
                let start = i;
                while i < n && reasons[i] == Drop::Road {
                    i += 1;
                }
                let c = p0 + dir * ((start + i) as f32 * 0.5 * seg);
                let mid_ring = self.capture;
                let mut out = dir.perp();
                if (c - mid_ring).dot(out) < 0.0 {
                    out = -out;
                }
                self.road_gates.push((c, out));
            } else {
                i += 1;
            }
        }
        let mut prev_kept = false;
        for (i, &r) in reasons.iter().enumerate() {
            let hedge_gap = matches!(kind, Line::Hedge) && r == Drop::Gate;
            if r != Drop::Keep && !hedge_gap {
                prev_kept = false;
                continue;
            }
            if !prev_kept {
                self.run += 1;
            }
            prev_kept = true;
            let mid = p0 + dir * ((i as f32 + 0.5) * seg);
            match kind {
                Line::Wall {
                    height,
                    style,
                    thick,
                } => {
                    let obb = Obb::new(mid, Vec2::new(seg * 0.5 + 1.0, thick * 0.5), yaw);
                    self.walls.push(Wall {
                        obb,
                        height,
                        style,
                        run: self.run,
                    });
                    // Gate pillars beside gates and road openings.
                    for (j, end) in [(i.wrapping_sub(1), -1.0f32), (i + 1, 1.0)] {
                        let opening = reasons
                            .get(j)
                            .is_some_and(|r| matches!(r, Drop::Gate | Drop::Road));
                        if opening {
                            let c = mid + dir * (end * (seg * 0.5 - 14.0));
                            let pillar = Obb::new(c, Vec2::new(16.0, thick * 0.5 + 6.0), yaw);
                            self.walls.push(Wall {
                                obb: pillar,
                                height: height + 28.0,
                                style,
                                run: self.run,
                            });
                        }
                    }
                }
                Line::Palisade | Line::Fence | Line::Hedge => {
                    let item = match kind {
                        Line::Palisade => PropKind::TimberPalisade,
                        Line::Hedge if hedge_gap => PropKind::HedgerowGap,
                        Line::Hedge => PropKind::Hedgerow,
                        _ => PropKind::WoodenFence,
                    };
                    // Counter-clockwise rings keep the buttresses (+Y) inside.
                    self.pieces.push(Piece {
                        item: Item::Prop(item),
                        p: mid,
                        yaw_deg: yaw.to_degrees(),
                        stack: 1,
                    });
                    self.feet
                        .push(Obb::new(mid, Vec2::new(seg * 0.5, thick * 0.5), yaw));
                }
            }
        }
    }

    /// Rectangular ring centred at local `(ca, cs)` with half extents `(ha, hs)`;
    /// `gates` are `(edge, t in 0..1 along the edge, width)`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn ring(
        &mut self,
        ca: f32,
        cs: f32,
        ha: f32,
        hs: f32,
        kinds: [Line; 4],
        gates: &[(Edge, f32, f32)],
    ) {
        let corners = [
            (ca - ha, cs - hs),
            (ca + ha, cs - hs),
            (ca + ha, cs + hs),
            (ca - ha, cs + hs),
        ];
        for (k, edge) in [Edge::S, Edge::E, Edge::N, Edge::W].into_iter().enumerate() {
            let (a0, s0) = corners[k];
            let (a1, s1) = corners[(k + 1) % 4];
            let gaps: Vec<(f32, f32)> = gates
                .iter()
                .filter(|g| g.0 == edge)
                .map(|g| (g.1, g.2))
                .collect();
            self.line(a0, s0, a1, s1, kinds[k], &gaps);
        }
    }

    // Pieces.

    /// Place `item` at world `p` (yaw degrees) when it fits; `stack` copies high.
    fn put_world(&mut self, item: Item, p: Vec2, yaw_deg: f32, stack: u8) -> bool {
        let piece = Piece {
            item,
            p,
            yaw_deg,
            stack: stack.max(1),
        };
        let obb = piece.obb();
        let t = self.t;
        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for q in Self::samples(&obb, 1) {
            if !self.land(q) || t.road_clear.sample(q.x, q.y) < 20.0 || self.on_bridge(q, 96.0) {
                return false;
            }
            let h = t.height.sample(q.x, q.y);
            lo = lo.min(h);
            hi = hi.max(h);
        }
        if hi - lo > 40.0 + obb.half.max_element() * 0.25 {
            return false;
        }
        if self.any_plot(&obb, 8.0, 8.0)
            || t.obstacles.iter().any(|o| o.overlaps(&obb, 6.0))
            || self.walls.iter().any(|w| w.obb.overlaps(&obb, 4.0))
            || self.feet.iter().any(|o| o.overlaps(&obb, 8.0))
        {
            return false;
        }
        self.feet.push(obb);
        self.pieces.push(piece);
        true
    }

    /// Place `item` at local `(a, s)` with a local yaw (degrees, relative to the road axis).
    pub(super) fn put(&mut self, item: Item, a: f32, s: f32, yaw_local: f32, stack: u8) -> bool {
        let p = self.f.at(a, s);
        let yaw = self.f.yaw_deg() + yaw_local;
        // Small nudges keep designed cover when a road or building edge is a little closer.
        for (na, ns) in [
            (0.0, 0.0),
            (0.0, 40.0),
            (0.0, -40.0),
            (40.0, 0.0),
            (-40.0, 0.0),
        ] {
            let q = p + self.f.u * na + self.f.v * ns;
            if self.put_world(item, q, yaw, stack) {
                return true;
            }
        }
        false
    }

    pub(super) fn model(&mut self, g: Gen, a: f32, s: f32, yaw_local: f32) -> bool {
        self.put(Item::Gen(g), a, s, yaw_local, 1)
    }

    pub(super) fn prop(&mut self, k: PropKind, a: f32, s: f32, yaw_local: f32) -> bool {
        self.put(Item::Prop(k), a, s, yaw_local, 1)
    }

    pub(super) fn crates(&mut self, a: f32, s: f32, yaw_local: f32, stack: u8) -> bool {
        self.put(Item::Prop(PropKind::SupplyCrate), a, s, yaw_local, stack)
    }

    /// Three sandbag piles in a shallow U facing local direction `facing_local` (degrees).
    pub(super) fn sandbag_nest(&mut self, a: f32, s: f32, facing_local: f32) {
        let c = self.f.at(a, s);
        let face = self.f.yaw_deg() + facing_local;
        let fwd = Vec2::from_angle(face.to_radians());
        let side = fwd.perp();
        let bags = Item::Stock(stock::SANDBAGS);
        let _ = self.put_world(bags, c, face + 90.0, 1);
        for sgn in [-1.0f32, 1.0] {
            let p = c + side * (sgn * 104.0) - fwd * 34.0;
            let _ = self.put_world(bags, p, face + 90.0 - sgn * 40.0, 1);
        }
    }

    /// Fuel drums or barrels in a tight cluster.
    pub(super) fn drums(&mut self, a: f32, s: f32, n: usize) {
        let c = self.f.at(a, s);
        for k in 0..n {
            let ang = k as f32 * 2.4;
            let p = c + Vec2::from_angle(ang) * (if k == 0 { 0.0 } else { 30.0 });
            let yaw = self.rng.range(0.0, 360.0);
            let _ = self.put_world(Item::Prop(PropKind::FuelDrum), p, yaw, 1);
        }
    }

    /// Short low wall (cover) of `len` along local yaw.
    pub(super) fn low_wall(
        &mut self,
        a: f32,
        s: f32,
        len: f32,
        yaw_local: f32,
        height: f32,
        style: WallStyle,
    ) {
        let d = Vec2::from_angle(yaw_local.to_radians());
        let (da, ds) = (d.x * len * 0.5, d.y * len * 0.5);
        self.line(
            a - da,
            s - ds,
            a + da,
            s + ds,
            Line::Wall {
                height,
                style,
                thick: 20.0,
            },
            &[],
        );
    }

    // Cover accounting.

    fn near(&self, p: Vec2) -> bool {
        (p - self.capture).length() < 600.0
    }

    fn cover_count(&self) -> usize {
        let mut runs: Vec<u32> = self
            .walls
            .iter()
            .filter(|w| w.height >= 44.0 && Self::samples(&w.obb, 1).any(|q| self.near(q)))
            .map(|w| w.run)
            .collect();
        runs.sort_unstable();
        runs.dedup();
        let pieces = self
            .pieces
            .iter()
            .filter(|p| p.item.is_cover() && self.near(p.p))
            .count();
        let buildings = self
            .plots
            .iter()
            .chain(self.t.plots.iter())
            .filter(|p| Self::samples(&p.obb(), 2).any(|q| self.near(q)))
            .count();
        runs.len() + pieces + buildings
    }

    /// Top up hard cover around the capture point to `want` objects from `palette`.
    pub(super) fn fill_cover(&mut self, want: usize, palette: &[Item]) {
        let phase = self.rng.range(0.0, 360.0);
        let mut k = 0usize;
        'outer: for r in [
            300.0f32, 400.0, 500.0, 220.0, 560.0, 350.0, 450.0, 160.0, 260.0, 530.0,
        ] {
            for step in 0..36 {
                if self.cover_count() >= want {
                    break 'outer;
                }
                let ang = (phase + step as f32 * 10.0 + r * 0.37).to_radians();
                let p = self.capture + Vec2::from_angle(ang) * r;
                // Long side faces the capture point; try the palette in turn at each spot.
                let yaw = ang.to_degrees() + 90.0;
                for j in 0..palette.len() {
                    let item = palette[(k + j) % palette.len()];
                    let stack = if matches!(item, Item::Prop(PropKind::SupplyCrate)) {
                        2
                    } else {
                        1
                    };
                    if self.put_world(item, p, yaw, stack) {
                        k += j + 1;
                        break;
                    }
                }
            }
        }
    }

    // Slots.

    /// Free spot of radius `r` on land, `road` clear of roads.
    fn spot_free(&self, p: Vec2, r: f32, road: f32) -> bool {
        let t = self.t;
        if !self.land(p) || t.road_clear.sample(p.x, p.y) < road + r {
            return false;
        }
        if t.height.normal(p.x, p.y).z < 0.9 {
            return false;
        }
        let probe = Obb::new(p, Vec2::splat(r), 0.0);
        !self.any_plot(&probe, 0.0, 0.0)
            && !t.obstacles.iter().any(|o| o.overlaps(&probe, 0.0))
            && !self.walls.iter().any(|w| w.obb.overlaps(&probe, 0.0))
            && !self.feet.iter().any(|o| o.overlaps(&probe, 0.0))
    }

    /// Distance from `p` to the nearest wall / building / cover piece (shelter score).
    fn shelter(&self, p: Vec2) -> f32 {
        let d_obb = |o: &Obb| {
            let d = p - o.c;
            let lx = (d.dot(o.u).abs() - o.half.x).max(0.0);
            let ly = (d.dot(o.u.perp()).abs() - o.half.y).max(0.0);
            Vec2::new(lx, ly).length()
        };
        self.walls
            .iter()
            .map(|w| d_obb(&w.obb))
            .chain(self.plots.iter().map(|p| d_obb(&p.obb())))
            .chain(
                self.pieces
                    .iter()
                    .filter(|p| p.item.is_cover())
                    .map(|p| d_obb(&p.obb())),
            )
            .fold(f32::INFINITY, f32::min)
    }

    /// Best sheltered free spot in `r_lo..r_hi` from `centre`.
    fn best_spot(
        &self,
        centre: Vec2,
        r_lo: f32,
        r_hi: f32,
        radius: f32,
        road: f32,
    ) -> Option<Vec2> {
        let mut best: Option<(f32, Vec2)> = None;
        let rings = 5;
        for i in 0..=rings {
            let r = r_lo + (r_hi - r_lo) * i as f32 / rings as f32;
            for k in 0..36 {
                let p = centre + Vec2::from_angle((k as f32 * 10.0).to_radians()) * r;
                if !self.spot_free(p, radius, road) {
                    continue;
                }
                let score = self.shelter(p) + (r - (r_lo + r_hi) * 0.5).abs() * 0.1;
                if best.is_none_or(|(s, _)| score < s) {
                    best = Some((score, p));
                }
            }
        }
        best.map(|(_, p)| p)
    }

    fn slots(&mut self) -> CompoundSlots {
        let c = self.capture;
        let face_c = |p: Vec2| {
            let d = c - p;
            d.y.atan2(d.x)
        };
        let command_post = self
            .best_spot(c, 280.0, 640.0, 96.0, 120.0)
            .map(|p| (p, face_c(p)));
        // MG nests just inside every vehicle gate, beside the road, firing outward.
        let mut mg_nests: Vec<(Vec2, f32)> = Vec::new();
        let gates = self.road_gates.clone();
        for (g, out) in gates {
            let side = out.perp();
            'g: for back in [140.0f32, 200.0, 260.0] {
                for lat in [300.0f32, -300.0, 380.0, -380.0] {
                    let p = g - out * back + side * lat;
                    // >= 64u of standing room behind the gun for the gunner.
                    if self.spot_free(p, 40.0, 60.0)
                        && self.spot_free(p - out * 72.0, 32.0, 24.0)
                        && mg_nests.iter().all(|(q, _)| (*q - p).length() > 300.0)
                    {
                        mg_nests.push((p, out.y.atan2(out.x)));
                        break 'g;
                    }
                }
            }
        }
        // Compounds without a vehicle gate still get nests on their rim, covering the
        // approaches that face the nearest roads.
        if mg_nests.len() < 2 {
            let mut cands: Vec<(f32, Vec2, f32)> = Vec::new();
            for k in 0..24 {
                let d = Vec2::from_angle((k as f32 * 15.0).to_radians());
                for r in [480.0f32, 560.0, 640.0] {
                    let p = c + d * r;
                    if !self.spot_free(p, 40.0, 60.0) || !self.spot_free(p - d * 72.0, 32.0, 24.0) {
                        continue;
                    }
                    let road = self
                        .t
                        .road_clear
                        .sample((c + d * 1_200.0).x, (c + d * 1_200.0).y);
                    cands.push((self.shelter(p) + road * 0.2, p, d.y.atan2(d.x)));
                }
            }
            cands.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (_, p, yaw) in cands {
                if mg_nests.len() >= 2 {
                    break;
                }
                if mg_nests.iter().all(|(q, _)| (*q - p).length() > 500.0) {
                    mg_nests.push((p, yaw));
                }
            }
        }
        let mut cabinets: Vec<(Vec2, f32)> = Vec::new();
        for _ in 0..2 {
            let mut best: Option<(f32, Vec2)> = None;
            for i in 0..=4 {
                let r = 180.0 + 80.0 * i as f32;
                for k in 0..36 {
                    let p = c + Vec2::from_angle((k as f32 * 10.0).to_radians()) * r;
                    if !self.spot_free(p, 32.0, 64.0)
                        || cabinets.iter().any(|(q, _)| (*q - p).length() < 160.0)
                        || command_post.is_some_and(|(q, _)| (q - p).length() < 140.0)
                    {
                        continue;
                    }
                    let score = self.shelter(p);
                    if best.is_none_or(|(s, _)| score < s) {
                        best = Some((score, p));
                    }
                }
            }
            if let Some((_, p)) = best {
                cabinets.push((p, face_c(p)));
            }
        }
        let (lo, hi) = territory_bounds(self.region);
        let mut spawn_groups: Vec<(Vec2, f32)> = Vec::new();
        // Strict pass first, then a relaxed one for crowded or hilly sites.
        for (rad, road) in [(96.0f32, 64.0f32), (64.0, 24.0)] {
            if spawn_groups.len() >= 3 {
                break;
            }
            let mut cands: Vec<(f32, Vec2)> = Vec::new();
            for r in [820.0f32, 900.0, 980.0, 1_060.0, 1_140.0] {
                for k in 0..60 {
                    let p = c + Vec2::from_angle((k as f32 * 6.0).to_radians()) * r;
                    let inside = p.x > lo[0] + 200.0
                        && p.x < hi[0] - 200.0
                        && p.y > lo[1] + 200.0
                        && p.y < hi[1] - 200.0;
                    if inside && self.spot_free(p, rad, road) {
                        cands.push((self.shelter(p), p));
                    }
                }
            }
            cands.sort_by(|a, b| a.0.total_cmp(&b.0));
            for (_, p) in cands {
                if spawn_groups.len() >= 4 {
                    break;
                }
                let ang = (p - c).y.atan2((p - c).x);
                if spawn_groups.iter().all(|(q, _)| {
                    let qa = (*q - c).y.atan2((*q - c).x);
                    let mut d = (ang - qa).abs();
                    if d > std::f32::consts::PI {
                        d = std::f32::consts::TAU - d;
                    }
                    d > 0.8
                }) {
                    spawn_groups.push((p, face_c(p)));
                }
            }
        }
        CompoundSlots {
            command_post,
            mg_nests,
            cabinets,
            spawn_groups,
        }
    }

    pub(super) fn finish(mut self) -> (Compound, Vec<Plot>) {
        let slots = self.slots();
        let cover_600 = self.cover_count();
        tracing::info!(
            site = self.id,
            buildings = self.plots.len(),
            walls = self.walls.len(),
            pieces = self.pieces.len(),
            cover_600,
            mg = slots.mg_nests.len(),
            spawn_groups = slots.spawn_groups.len(),
            "ironvalley compound"
        );
        (
            Compound {
                site_id: self.id,
                capture: self.capture,
                walls: self.walls,
                pieces: self.pieces,
                slots,
                cover_600,
            },
            self.plots,
        )
    }
}
