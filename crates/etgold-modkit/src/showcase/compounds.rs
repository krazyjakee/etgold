//! Iron Valley capture-site compounds: every `CAPTURE_SITES` site becomes an ET-style fortified
//! place to fight in instead of a strip of houses along a road.
//!
//! Each compound has
//! - an **inner ring** (walled churchyard, manor courtyard, mill yard, customs yard, market
//!   square, depot yard or the radar revetments) around the capture point, which sits off the
//!   carriageway so the fight happens in the yard and not on the open road,
//! - an **outer ring** of building backs, garden walls and timber palisades with a vehicle gate
//!   wherever a road crosses it plus footpath gates, enclosing yards, gardens and alleys,
//! - at least a dozen pieces of hard cover around the capture point (low walls, carts, wells,
//!   tombs, crates, sandbags, rubble with collision),
//! - furnished interiors (see [`furniture`]).
//!
//! Everything is laid out relative to `site()`, the site's road and the terrain, never fixed
//! world coordinates, and every building / wall / piece is validated against roads, the river,
//! bridges and other plots, so moved sites and roads degrade gracefully (pieces are skipped,
//! never forced). Walls are world brushes; buildings are plots; cover and dressing pieces are
//! instances. Walls and pieces are pushed into `Terrain::obstacles` so scatter, dressing and
//! spawns avoid them.

mod furniture;

use std::fmt::Write as _;

use etgold_bsp::{EgwInstance, EgwLodEntry};
use glam::Vec2;

pub(super) use self::furniture::{Gen, furnish_interiors, generated_glbs};
use super::props::PropKind;
use super::stock::{self, StockModel};
use super::terrain::{Obb, Plot, RIVER_CLEARANCE, Terrain, river_carve_weight, river_x, site};
use super::{CAPTURE_SITES, IRON_VALLEY_HALF_EXTENT as HALF};
use crate::noise::SplitMix64;

/// Gameplay slots a compound offers to the objectives / spawns pass.
#[derive(Debug, Clone, Default)]
pub(super) struct CompoundSlots {
    /// Command post spot `(world XY, yaw radians)` inside the compound.
    pub command_post: Option<(Vec2, f32)>,
    /// MG42 nests overlooking the approaches (yaw = firing direction).
    pub mg_nests: Vec<(Vec2, f32)>,
    /// Health / ammo cabinet spots (yaw = facing out from the wall).
    pub cabinets: Vec<(Vec2, f32)>,
    /// Sheltered spots 800–1200u from the capture point for forward spawn groups.
    pub spawn_groups: Vec<(Vec2, f32)>,
}

/// Stock surfaces of compound walls `(cap, sides)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WallStyle {
    /// Rubble-stone farm / garden walls.
    Fieldstone,
    /// Dressed church stone (churchyard walls).
    Churchyard,
    /// Rendered town walls.
    Plaster,
    /// Board-formed concrete (customs yard, depot, radar revetments).
    Concrete,
}

impl WallStyle {
    pub(super) const fn shaders(self) -> (&'static str, &'static str) {
        match self {
            Self::Fieldstone => (
                "textures/town_wall/town_c38a",
                "textures/town_wall/town_c38a",
            ),
            Self::Churchyard => (
                "textures/castle_wall/castle_c17",
                "textures/town_wall/church_c01dm",
            ),
            Self::Plaster => (
                "textures/castle_wall/castle_c17",
                "textures/town_wall/town_c61a",
            ),
            Self::Concrete => (
                "textures/miltary_wall/concrete_m01",
                "textures/miltary_wall/concrete_m01",
            ),
        }
    }
}

/// Wall segment (world brush standing on the terrain).
#[derive(Debug, Clone)]
pub(super) struct Wall {
    pub obb: Obb,
    pub height: f32,
    pub style: WallStyle,
    /// Contiguous run index (one run = one cover object).
    pub run: u32,
}

/// Placeable compound piece.
#[derive(Debug, Clone, Copy)]
pub(super) enum Item {
    Prop(PropKind),
    Stock(StockModel),
    Gen(Gen),
}

impl Item {
    /// Footprint half extents (local X, Y) around [`Self::local_center`].
    fn half(self) -> Vec2 {
        match self {
            Self::Prop(k) => k.half_footprint(),
            Self::Gen(g) => g.half(),
            Self::Stock(m) => {
                let (lo, hi) = m.bounds;
                Vec2::new(hi[0] - lo[0], hi[1] - lo[1]) * 0.5
            }
        }
    }

    /// Model-space XY centre of the footprint (stock models are not always centred).
    fn local_center(self) -> Vec2 {
        match self {
            Self::Stock(m) => {
                let (lo, hi) = m.bounds;
                Vec2::new(lo[0] + hi[0], lo[1] + hi[1]) * 0.5
            }
            _ => Vec2::ZERO,
        }
    }

    /// Hard cover (stops movement and bullets, at least waist high).
    fn is_cover(self) -> bool {
        match self {
            Self::Prop(k) => matches!(
                k,
                PropKind::SupplyCrate
                    | PropKind::TarpCargoStack
                    | PropKind::TimberLogPile
                    | PropKind::Haystack
                    | PropKind::StoneWallRuined
                    | PropKind::TimberPalisade
                    | PropKind::Hedgerow
                    | PropKind::FuelDrum
                    | PropKind::FieldGenerator
            ),
            Self::Stock(m) => {
                m.path == stock::SANDBAGS.path
                    || m.path == stock::TRUCK_WRECK.path
                    || m.path == stock::DRAGON_TEETH.path
                    || m.path == stock::SPOOL.path
            }
            Self::Gen(g) => g.is_cover(),
        }
    }

    /// Linear segments pitched to follow the terrain between their ends.
    fn is_segment(self) -> bool {
        matches!(
            self,
            Self::Prop(
                PropKind::TimberPalisade
                    | PropKind::WoodenFence
                    | PropKind::StoneWallRuined
                    | PropKind::Hedgerow
                    | PropKind::HedgerowGap
            )
        )
    }

    fn path(self) -> String {
        match self {
            Self::Prop(k) => k.path(),
            Self::Stock(m) => m.path.to_owned(),
            Self::Gen(g) => g.path(),
        }
    }
}

/// Placed compound piece.
#[derive(Debug, Clone)]
pub(super) struct Piece {
    pub item: Item,
    pub p: Vec2,
    pub yaw_deg: f32,
    /// Copies stacked on top of each other (crates), `>= 1`.
    pub stack: u8,
}

impl Piece {
    fn obb(&self) -> Obb {
        let yaw = self.yaw_deg.to_radians();
        let c = self.p + Vec2::from_angle(yaw).rotate(self.item.local_center());
        Obb::new(c, self.item.half(), yaw)
    }
}

/// A capture site's compound.
#[derive(Debug, Clone)]
pub(super) struct Compound {
    pub site_id: &'static str,
    /// Capture point (centre of the inner ring).
    pub capture: Vec2,
    pub walls: Vec<Wall>,
    pub pieces: Vec<Piece>,
    pub slots: CompoundSlots,
    /// Hard-cover objects within 600u of the capture point (wall runs, cover pieces, buildings).
    pub cover_600: usize,
}

/// Local frame of a compound: `u` along the site's road, `v` across it (left).
#[derive(Debug, Clone, Copy)]
struct Frame {
    o: Vec2,
    u: Vec2,
    v: Vec2,
}

impl Frame {
    fn at(&self, a: f32, s: f32) -> Vec2 {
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
enum Face {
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
enum Edge {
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
enum Line {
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

struct Plan<'a> {
    t: &'a Terrain,
    id: &'static str,
    region: &'static str,
    f: Frame,
    capture: Vec2,
    cluster: u32,
    plots: Vec<Plot>,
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
    fn new(t: &'a Terrain, id: &'static str, cluster: u32, yard: f32) -> Self {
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

    // --- validation -------------------------------------------------------------------------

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

    fn samples(obb: &Obb, n: i32) -> impl Iterator<Item = Vec2> + '_ {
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

    // --- buildings --------------------------------------------------------------------------

    /// Place a building at local `(a, s)` with its front facing `face`, nudging it outward
    /// (away from the road) when the exact spot is blocked.
    fn building(&mut self, kind: PropKind, a: f32, s: f32, face: Face) -> bool {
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
    fn fixed(&mut self, kind: PropKind, dx: f32, dy: f32, yaw_deg: f32) -> bool {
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

    // --- barriers ---------------------------------------------------------------------------

    /// Barrier from local `(a0, s0)` to `(a1, s1)`; `gaps` are `(t in 0..1, width)`. Chunks over
    /// roads become vehicle gates, chunks over buildings let the building close the line.
    fn line(&mut self, a0: f32, s0: f32, a1: f32, s1: f32, kind: Line, gaps: &[(f32, f32)]) {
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
    fn ring(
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

    // --- pieces -----------------------------------------------------------------------------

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
    fn put(&mut self, item: Item, a: f32, s: f32, yaw_local: f32, stack: u8) -> bool {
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

    fn model(&mut self, g: Gen, a: f32, s: f32, yaw_local: f32) -> bool {
        self.put(Item::Gen(g), a, s, yaw_local, 1)
    }

    fn prop(&mut self, k: PropKind, a: f32, s: f32, yaw_local: f32) -> bool {
        self.put(Item::Prop(k), a, s, yaw_local, 1)
    }

    fn crates(&mut self, a: f32, s: f32, yaw_local: f32, stack: u8) -> bool {
        self.put(Item::Prop(PropKind::SupplyCrate), a, s, yaw_local, stack)
    }

    /// Three sandbag piles in a shallow U facing local direction `facing_local` (degrees).
    fn sandbag_nest(&mut self, a: f32, s: f32, facing_local: f32) {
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
    fn drums(&mut self, a: f32, s: f32, n: usize) {
        let c = self.f.at(a, s);
        for k in 0..n {
            let ang = k as f32 * 2.4;
            let p = c + Vec2::from_angle(ang) * (if k == 0 { 0.0 } else { 30.0 });
            let yaw = self.rng.range(0.0, 360.0);
            let _ = self.put_world(Item::Prop(PropKind::FuelDrum), p, yaw, 1);
        }
    }

    /// Short low wall (cover) of `len` along local yaw.
    fn low_wall(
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

    // --- cover accounting -------------------------------------------------------------------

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
    fn fill_cover(&mut self, want: usize, palette: &[Item]) {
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

    // --- slots ------------------------------------------------------------------------------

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
        let (lo, hi) = super::territory_bounds(self.region);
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

    fn finish(mut self) -> (Compound, Vec<Plot>) {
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

/// Watermill hero building of Millford west (M3a's authored `watermill`; local `+X` is the
/// wheel / river side).
fn mill_kind() -> PropKind {
    PropKind::Watermill
}

const LOW_STONE: Line = Line::Wall {
    height: 60.0,
    style: WallStyle::Fieldstone,
    thick: 22.0,
};
const GARDEN: Line = Line::Wall {
    height: 104.0,
    style: WallStyle::Fieldstone,
    thick: 24.0,
};
const ESTATE: Line = Line::Wall {
    height: 132.0,
    style: WallStyle::Fieldstone,
    thick: 28.0,
};
const CHURCHYARD: Line = Line::Wall {
    height: 60.0,
    style: WallStyle::Churchyard,
    thick: 22.0,
};
const TOWN: Line = Line::Wall {
    height: 112.0,
    style: WallStyle::Plaster,
    thick: 24.0,
};
const CONCRETE: Line = Line::Wall {
    height: 120.0,
    style: WallStyle::Concrete,
    thick: 24.0,
};
const PARAPET: Line = Line::Wall {
    height: 64.0,
    style: WallStyle::Concrete,
    thick: 28.0,
};

fn farm_palette() -> Vec<Item> {
    vec![
        Item::Gen(Gen::Cart),
        Item::Prop(PropKind::Haystack),
        Item::Prop(PropKind::TimberLogPile),
        Item::Prop(PropKind::SupplyCrate),
        Item::Gen(Gen::Trough),
        Item::Prop(PropKind::StoneWallRuined),
        Item::Stock(stock::SANDBAGS),
    ]
}

fn town_palette() -> Vec<Item> {
    vec![
        Item::Prop(PropKind::SupplyCrate),
        Item::Stock(stock::SANDBAGS),
        Item::Gen(Gen::Rubble),
        Item::Gen(Gen::Cart),
        Item::Prop(PropKind::StoneWallRuined),
        Item::Prop(PropKind::TarpCargoStack),
    ]
}

fn military_palette() -> Vec<Item> {
    vec![
        Item::Stock(stock::SANDBAGS),
        Item::Prop(PropKind::SupplyCrate),
        Item::Prop(PropKind::TarpCargoStack),
        Item::Gen(Gen::Rubble),
        Item::Stock(stock::SPOOL),
        Item::Prop(PropKind::FuelDrum),
        Item::Prop(PropKind::FieldGenerator),
    ]
}

/// Westbrook: church-square town. The capture point is the walled churchyard north of the
/// square; houses line the square and the street, gardens and barns behind garden walls.
fn westbrook(p: &mut Plan<'_>) {
    p.capture = p.f.at(0.0, 430.0);
    use Face::{E, N, S, W};
    use PropKind::{Barn, Church, Cottage, Farmhouse, House};
    p.building(Church, -40.0, 760.0, S);
    p.building(House, -960.0, 440.0, S);
    p.building(Cottage, 940.0, 430.0, S);
    p.building(Barn, -1_030.0, 1_010.0, E);
    p.building(Farmhouse, 1_010.0, 980.0, W);
    // South side of the square (the lane leaves south-east between them).
    p.building(House, -860.0, -440.0, N);
    p.building(Cottage, -340.0, -420.0, N);
    p.building(House, 760.0, -440.0, N);
    p.building(Farmhouse, 1_180.0, -470.0, N);
    p.building(Cottage, -1_120.0, -950.0, E);

    // Churchyard: waist-high church-stone wall, square gate + three lychgates.
    p.ring(
        0.0,
        600.0,
        640.0,
        400.0,
        [CHURCHYARD; 4],
        &[
            (Edge::S, 0.5, 300.0),
            (Edge::S, 0.1, 104.0),
            (Edge::E, 0.45, 112.0),
            (Edge::W, 0.6, 112.0),
            (Edge::N, 0.85, 104.0),
        ],
    );
    // Graves and tombs (west), well and cart (east), a sandbagged gate post.
    for (a, s) in [(-470.0, 300.0), (-470.0, 450.0), (-320.0, 300.0)] {
        p.model(Gen::Tomb, a, s, 0.0);
    }
    for k in 0..5 {
        p.model(Gen::Headstone, -580.0 + k as f32 * 48.0, 380.0, 0.0);
        p.model(Gen::Headstone, -560.0 + k as f32 * 48.0, 520.0, 0.0);
    }
    p.model(Gen::Well, 300.0, 360.0, 0.0);
    p.model(Gen::Cart, 470.0, 290.0, 20.0);
    p.crates(160.0, 480.0, 10.0, 2);
    p.model(Gen::Rubble, 540.0, 470.0, 35.0);
    p.prop(PropKind::StoneWallRuined, -130.0, 470.0, 0.0);
    p.sandbag_nest(-180.0, 270.0, -90.0);
    // Square (south verge) and the street.
    p.model(Gen::Trough, -560.0, -250.0, 0.0);
    p.model(Gen::Stall, 380.0, -260.0, 0.0);
    p.model(Gen::Cart, -100.0, -270.0, -8.0);
    p.crates(150.0, -250.0, 0.0, 2);
    // Town perimeter: garden walls with alleys; the roads open vehicle gates.
    p.ring(
        0.0,
        150.0,
        1_480.0,
        1_250.0,
        [GARDEN; 4],
        &[
            (Edge::S, 0.3, 128.0),
            (Edge::E, 0.7, 128.0),
            (Edge::N, 0.5, 128.0),
            (Edge::W, 0.35, 128.0),
        ],
    );
    // Back gardens behind the south row.
    p.line(
        -1_380.0,
        -720.0,
        -160.0,
        -720.0,
        Line::Fence,
        &[(0.5, 120.0)],
    );
    p.prop(PropKind::Haystack, -700.0, -900.0, 10.0);
    p.prop(PropKind::TimberLogPile, 300.0, -800.0, 0.0);
    p.model(Gen::Cart, 800.0, -880.0, 70.0);
    p.prop(PropKind::Haystack, -1_200.0, 640.0, 0.0);
    p.prop(PropKind::TimberLogPile, 1_250.0, 560.0, 90.0);
    p.fill_cover(19, &town_palette());
}

/// Kesselfeld: walled manor farm estate around a courtyard south of the road.
fn kesselfeld(p: &mut Plan<'_>) {
    p.capture = p.f.at(0.0, -520.0);
    use Face::{E, N, S, W};
    use PropKind::{Barn, Cottage, Farmhouse, Warehouse};
    p.building(Farmhouse, 0.0, -1_080.0, N);
    p.building(Barn, -470.0, -740.0, E);
    p.building(Cottage, 500.0, -650.0, W);
    p.building(Warehouse, -640.0, 520.0, S);
    p.building(Cottage, 680.0, 430.0, S);
    p.building(Barn, -1_150.0, -1_000.0, E);
    p.building(Cottage, 1_120.0, -900.0, W);
    // Estate wall: tall rubble stone, main gate on the road, three wicket gates.
    p.ring(
        0.0,
        -780.0,
        720.0,
        480.0,
        [ESTATE; 4],
        &[
            (Edge::N, 0.5, 300.0),
            (Edge::E, 0.5, 112.0),
            (Edge::W, 0.4, 112.0),
            (Edge::S, 0.3, 112.0),
        ],
    );
    // Courtyard: well, hay cart, trough, haystack, crates, log pile, a sandbagged gate.
    p.model(Gen::Well, 40.0, -640.0, 0.0);
    p.model(Gen::Cart, -130.0, -460.0, 30.0);
    p.model(Gen::Trough, 190.0, -780.0, 90.0);
    p.prop(PropKind::Haystack, -150.0, -780.0, 0.0);
    p.crates(230.0, -460.0, 0.0, 2);
    p.prop(PropKind::TimberLogPile, -170.0, -620.0, 90.0);
    p.model(Gen::Rubble, 260.0, -600.0, 15.0);
    p.sandbag_nest(240.0, -360.0, 90.0);
    // Field walls / palisade around the outer yards and paddocks.
    p.ring(
        0.0,
        -300.0,
        1_420.0,
        1_250.0,
        [LOW_STONE, Line::Palisade, Line::Palisade, LOW_STONE],
        &[
            (Edge::S, 0.6, 140.0),
            (Edge::E, 0.3, 140.0),
            (Edge::N, 0.25, 140.0),
            (Edge::W, 0.7, 140.0),
        ],
    );
    p.prop(PropKind::Haystack, 1_000.0, -1_350.0, 20.0);
    p.prop(PropKind::TimberLogPile, -980.0, 300.0, 0.0);
    p.model(Gen::Cart, 900.0, 250.0, -30.0);
    p.fill_cover(19, &farm_palette());
}

/// Hollow Farm: farmstead in a hollow, barns in a U around the yard north of the road.
fn hollow_farm(p: &mut Plan<'_>) {
    p.capture = p.f.at(0.0, 440.0);
    use Face::{E, N, S, W};
    use PropKind::{Barn, Cottage, Farmhouse, House};
    p.building(Barn, -560.0, 560.0, E);
    p.building(Barn, 560.0, 560.0, W);
    p.building(Farmhouse, 0.0, 1_000.0, S);
    p.building(Cottage, -420.0, -430.0, N);
    p.building(House, 760.0, -440.0, N);
    p.building(Cottage, 1_150.0, 960.0, W);
    // Low drystone wall on the road side, palisade round the back of the steading.
    p.ring(
        0.0,
        760.0,
        840.0,
        540.0,
        [LOW_STONE, Line::Hedge, Line::Hedge, Line::Hedge],
        &[
            (Edge::S, 0.5, 300.0),
            (Edge::E, 0.5, 120.0),
            (Edge::N, 0.75, 120.0),
            (Edge::W, 0.3, 120.0),
        ],
    );
    p.prop(PropKind::Haystack, -170.0, 660.0, 10.0);
    p.prop(PropKind::Haystack, 190.0, 300.0, 40.0);
    p.model(Gen::Cart, -160.0, 330.0, -20.0);
    p.model(Gen::Trough, 160.0, 660.0, 0.0);
    p.prop(PropKind::TimberLogPile, 220.0, 520.0, 90.0);
    p.crates(-220.0, 490.0, 0.0, 1);
    p.model(Gen::Rubble, 20.0, 760.0, 60.0);
    p.prop(PropKind::StoneWallRuined, -40.0, 560.0, 0.0);
    // Paddock fences and a hay barn yard outside.
    p.line(
        -1_400.0,
        1_400.0,
        1_400.0,
        1_400.0,
        Line::Hedge,
        &[(0.3, 160.0), (0.7, 160.0)],
    );
    p.line(
        -1_300.0,
        200.0,
        -1_300.0,
        1_300.0,
        Line::Hedge,
        &[(0.5, 160.0)],
    );
    p.prop(PropKind::Haystack, -1_000.0, 1_150.0, 0.0);
    p.prop(PropKind::Haystack, 900.0, 1_250.0, 30.0);
    p.prop(PropKind::TimberLogPile, -950.0, -700.0, 0.0);
    p.fill_cover(19, &farm_palette());
}

/// Eastvale: market village. The market square opens off the main street (south side) with a
/// market street leaving it to the south; the lane leaves the street northward.
fn eastvale(p: &mut Plan<'_>) {
    p.capture = p.f.at(0.0, -480.0);
    use Face::{E, N, S, W};
    use PropKind::{Barn, Cottage, Farmhouse, House, Warehouse};
    p.building(House, -780.0, -460.0, E);
    p.building(Cottage, -770.0, -960.0, E);
    p.building(House, 780.0, -460.0, W);
    p.building(House, 780.0, -990.0, W);
    p.building(Cottage, -330.0, -1_150.0, N);
    p.building(Farmhouse, 390.0, -1_170.0, N);
    // North side of the street.
    p.building(House, -680.0, 430.0, S);
    p.building(Cottage, 400.0, 420.0, S);
    p.building(House, 1_000.0, 430.0, S);
    p.building(Warehouse, -1_100.0, 1_000.0, S);
    p.building(Barn, 1_150.0, -1_200.0, W);
    // Market square: low rendered wall along the street with two openings, market street south.
    p.ring(
        0.0,
        -580.0,
        560.0,
        380.0,
        [
            Line::Wall {
                height: 52.0,
                style: WallStyle::Plaster,
                thick: 20.0,
            },
            TOWN,
            Line::Wall {
                height: 52.0,
                style: WallStyle::Plaster,
                thick: 20.0,
            },
            TOWN,
        ],
        &[
            (Edge::N, 0.22, 220.0),
            (Edge::N, 0.78, 220.0),
            (Edge::S, 0.5, 170.0),
        ],
    );
    for (a, s, yaw) in [
        (-300.0, -410.0, 0.0),
        (300.0, -410.0, 0.0),
        (-300.0, -760.0, 180.0),
        (300.0, -760.0, 180.0),
    ] {
        p.model(Gen::Stall, a, s, yaw);
    }
    p.model(Gen::Well, 0.0, -600.0, 0.0);
    p.model(Gen::Cart, -130.0, -840.0, 90.0);
    p.crates(170.0, -320.0, 0.0, 2);
    p.crates(-460.0, -620.0, 90.0, 3);
    p.prop(PropKind::TarpCargoStack, 460.0, -600.0, 90.0);
    p.sandbag_nest(0.0, -300.0, 90.0);
    // Town wall.
    p.ring(
        0.0,
        -250.0,
        1_460.0,
        1_250.0,
        [TOWN; 4],
        &[
            (Edge::S, 0.5, 140.0),
            (Edge::E, 0.3, 128.0),
            (Edge::N, 0.7, 128.0),
            (Edge::W, 0.6, 128.0),
        ],
    );
    p.model(Gen::Rubble, -300.0, 700.0, 10.0);
    p.prop(PropKind::TimberLogPile, 700.0, 800.0, 0.0);
    p.model(Gen::Cart, -1_100.0, -500.0, 60.0);
    p.fill_cover(19, &town_palette());
}

/// Millford west: mill town around the watermill yard north of the highway.
fn millford_w(p: &mut Plan<'_>) {
    // Frame on the watermill (M1's quay on the west bank): `u` = the mill's local +X (wheel,
    // towards the river), `v` = its local +Y (back). The mill yard opens in front of its door
    // (-v) and the town runs back from the yard down to the highway.
    let (mill_c, mill_yaw) = super::terrain::watermill_site();
    let u = Vec2::from_angle(mill_yaw);
    p.f = Frame {
        o: mill_c,
        u,
        v: u.perp(),
    };
    p.plots.push(Plot {
        kind: mill_kind(),
        center: mill_c,
        yaw_deg: mill_yaw.to_degrees(),
        z: 0.0,
        cluster: p.cluster,
    });
    p.capture = p.f.at(-700.0, -660.0);
    use Face::{E, N, S};
    use PropKind::{Barn, Cottage, House, Warehouse};
    // Granary and miller's cottage close the yard to the west, a barn behind the mill.
    p.building(Warehouse, -1300.0, -560.0, E);
    p.building(Cottage, -1100.0, 160.0, S);
    p.building(Barn, -1790.0, 250.0, E);
    // Town between the yard and the highway.
    p.building(House, -1300.0, -1_380.0, N);
    p.building(House, -720.0, -1_400.0, N);
    p.building(Cottage, -210.0, -1_380.0, N);
    p.building(House, -1890.0, -1_050.0, E);
    p.ring(
        -740.0,
        -620.0,
        560.0,
        400.0,
        [GARDEN; 4],
        &[
            (Edge::S, 0.5, 300.0),
            (Edge::W, 0.6, 112.0),
            (Edge::E, 0.4, 112.0),
        ],
    );
    // Mill yard: sacks and crates waiting for the mill, a cart, timber and a trough.
    p.model(Gen::Cart, -800.0, -560.0, 15.0);
    p.crates(-1020.0, -760.0, 0.0, 2);
    p.prop(PropKind::TarpCargoStack, -500.0, -820.0, 0.0);
    p.model(Gen::Rubble, -1060.0, -420.0, 50.0);
    p.prop(PropKind::TimberLogPile, -480.0, -480.0, 0.0);
    p.model(Gen::Trough, -660.0, -380.0, 0.0);
    p.crates(-870.0, -880.0, 20.0, 1);
    p.model(Gen::Well, -740.0, -760.0, 0.0);
    p.sandbag_nest(-740.0, -960.0, -90.0);
    p.ring(
        -940.0,
        -650.0,
        1_100.0,
        1_050.0,
        [TOWN; 4],
        &[
            (Edge::S, 0.5, 128.0),
            (Edge::N, 0.4, 128.0),
            (Edge::W, 0.3, 128.0),
            (Edge::W, 0.75, 128.0),
        ],
    );
    p.model(Gen::Stall, -1040.0, -1_150.0, 0.0);
    p.prop(PropKind::Haystack, -1540.0, 0.0, 0.0);
    p.fill_cover(19, &town_palette());
}

/// Millford east: bridgehead customs and warehouse yard south of the highway.
fn millford_e(p: &mut Plan<'_>) {
    p.capture = p.f.at(300.0, -560.0);
    use Face::{N, S, W};
    use PropKind::{Cottage, House, Warehouse};
    p.building(Warehouse, 300.0, -1_100.0, N);
    p.building(House, 780.0, -640.0, W);
    p.building(House, 700.0, 440.0, S);
    p.building(Cottage, 1_200.0, 430.0, S);
    p.building(Warehouse, 1_350.0, -900.0, W);
    // Customs yard: concrete wall, barrier gate on the highway, side and rear gates.
    p.ring(
        300.0,
        -820.0,
        640.0,
        480.0,
        [CONCRETE; 4],
        &[
            (Edge::N, 0.45, 320.0),
            (Edge::E, 0.5, 112.0),
            (Edge::W, 0.4, 112.0),
            (Edge::S, 0.7, 112.0),
        ],
    );
    p.prop(PropKind::TarpCargoStack, 60.0, -680.0, 0.0);
    p.prop(PropKind::TarpCargoStack, 460.0, -450.0, 90.0);
    p.prop(PropKind::TarpCargoStack, -180.0, -840.0, 90.0);
    p.crates(150.0, -450.0, 0.0, 2);
    p.crates(-160.0, -600.0, 15.0, 3);
    p.crates(320.0, -740.0, 0.0, 2);
    p.drums(500.0, -760.0, 4);
    p.put(Item::Stock(stock::TRUCK_WRECK), -120.0, -740.0, 80.0, 1);
    p.sandbag_nest(130.0, -380.0, 90.0);
    p.put(Item::Stock(stock::SPOOL), -250.0, -420.0, 0.0, 1);
    // Bridgehead approach: dragon's teeth and a palisade screen toward the river.
    for k in 0..4 {
        p.put(
            Item::Stock(stock::DRAGON_TEETH),
            -420.0,
            -360.0 - k as f32 * 120.0,
            90.0,
            1,
        );
    }
    p.line(
        -700.0,
        300.0,
        -700.0,
        1_100.0,
        Line::Palisade,
        &[(0.5, 140.0)],
    );
    p.line(
        -700.0,
        -300.0,
        -700.0,
        -1_300.0,
        Line::Palisade,
        &[(0.5, 140.0)],
    );
    p.fill_cover(19, &military_palette());
}

/// Rail Depot: engine shed and platform yard (world axes; the yard is the capture zone).
fn rail_depot(p: &mut Plan<'_>) {
    use PropKind::{Bunker, CamoNetCanopy, RadioMast, Warehouse, Watchtower};
    for (dx, dy, kind, yaw) in [
        (-860.0, -520.0, Warehouse, 90.0),
        (-860.0, 460.0, Warehouse, 90.0),
        // Engine shed at the head of the sidings, facing the yard.
        (310.0, 1_420.0, Warehouse, 180.0),
        (-1_440.0, -30.0, Bunker, 90.0),
        (-1_360.0, -860.0, Watchtower, 0.0),
        (1_160.0, 840.0, Watchtower, 0.0),
        (-1_340.0, 380.0, RadioMast, 0.0),
        (-240.0, -960.0, CamoNetCanopy, 90.0),
    ] {
        p.fixed(kind, dx, dy, yaw);
    }
    // Yard walls (the timber palisade along the sidings is depot dressing).
    p.line(
        -1_560.0,
        -1_250.0,
        -1_560.0,
        1_200.0,
        CONCRETE,
        &[(0.75, 120.0)],
    );
    p.line(
        -1_560.0,
        -1_250.0,
        400.0,
        -1_250.0,
        CONCRETE,
        &[(0.55, 300.0), (0.85, 112.0)],
    );
    p.line(
        400.0,
        1_220.0,
        -1_560.0,
        1_220.0,
        CONCRETE,
        &[(0.85, 120.0)],
    );
    // Concrete blast walls and freight across the yard.
    p.low_wall(-420.0, -260.0, 200.0, 90.0, 72.0, WallStyle::Concrete);
    p.low_wall(-120.0, 380.0, 220.0, 0.0, 72.0, WallStyle::Concrete);
    p.low_wall(100.0, -420.0, 180.0, 0.0, 72.0, WallStyle::Concrete);
    p.crates(-320.0, 220.0, 0.0, 2);
    p.crates(-200.0, -340.0, 10.0, 3);
    p.put(Item::Stock(stock::SPOOL), 80.0, 300.0, 0.0, 1);
    p.put(Item::Stock(stock::SPOOL), -460.0, 40.0, 90.0, 1);
    p.put(Item::Stock(stock::TRUCK_WRECK), -560.0, 560.0, -10.0, 1);
    p.model(Gen::Rubble, 40.0, -560.0, 20.0);
    p.drums(-120.0, 120.0, 3);
    p.sandbag_nest(-380.0, -620.0, -90.0);
    p.model(Gen::Workbench, -560.0, -160.0, 90.0);
    p.prop(PropKind::FieldGenerator, -520.0, -280.0, 90.0);
    p.fill_cover(19, &military_palette());
}

/// Radar Hill: bunker complex ringed around the dish (300u around the centre stay clear).
fn radar_hill(p: &mut Plan<'_>) {
    use PropKind::{Bunker, CamoNetCanopy, RadioMast, Sandbags, Watchtower};
    for (dx, dy, kind, yaw) in [
        (-420.0, -180.0, Bunker, 15.0),
        (420.0, -210.0, Bunker, -20.0),
        (-140.0, 640.0, Bunker, 180.0),
        (-680.0, 220.0, Watchtower, 0.0),
        (680.0, 200.0, Watchtower, 0.0),
        (300.0, 330.0, RadioMast, 0.0),
        (-560.0, 440.0, CamoNetCanopy, -35.0),
        (590.0, -20.0, CamoNetCanopy, 180.0),
        (-160.0, -640.0, Sandbags, 0.0),
        (160.0, -640.0, Sandbags, 0.0),
        (-660.0, -260.0, Sandbags, 90.0),
        (660.0, -260.0, Sandbags, 90.0),
    ] {
        p.fixed(kind, dx, dy, yaw);
    }
    // Revetments around the dish (r 330..430), leaving the inner 300u clear.
    for k in 0..6 {
        let ang = 30.0 + k as f32 * 60.0;
        let d = Vec2::from_angle(f32::to_radians(ang)) * 380.0;
        p.low_wall(d.x, d.y, 180.0, ang + 90.0, 88.0, WallStyle::Concrete);
    }
    // Outer parapet ring with the track gate and three footpath gaps.
    let r = 760.0;
    let n = 16;
    for k in 0..n {
        let a0 = f32::to_radians(k as f32 * 360.0 / n as f32 + 11.25);
        let a1 = f32::to_radians((k + 1) as f32 * 360.0 / n as f32 + 11.25);
        // Footpath gaps (S, W, E-south-east).
        if matches!(k, 3 | 7 | 15) {
            continue;
        }
        let (q0, q1) = (Vec2::from_angle(a0) * r, Vec2::from_angle(a1) * r);
        p.line(q0.x, q0.y, q1.x, q1.y, PARAPET, &[]);
    }
    p.crates(-260.0, -440.0, 15.0, 2);
    p.crates(260.0, 460.0, -10.0, 1);
    p.drums(320.0, -460.0, 3);
    p.model(Gen::Rubble, -520.0, -460.0, 30.0);
    p.model(Gen::Rubble, 520.0, 480.0, 70.0);
    p.prop(PropKind::TarpCargoStack, -380.0, 300.0, 60.0);
    p.prop(PropKind::FieldGenerator, 200.0, 360.0, -30.0);
    p.fill_cover(19, &military_palette());
}

/// Lay out every capture-site compound (called from `place_all_plots`).
pub(super) fn place_compounds(t: &mut Terrain) {
    type CompoundSpec = (&'static str, u32, f32, fn(&mut Plan<'_>));
    let order: [CompoundSpec; 8] = [
        ("radar_hill", 1, 0.0, radar_hill),
        ("rail_depot", 9, 0.0, rail_depot),
        ("westbrook", 2, 1.0, westbrook),
        ("eastvale", 7, -1.0, eastvale),
        ("kesselfeld", 3, -1.0, kesselfeld),
        ("hollow_farm", 6, 1.0, hollow_farm),
        ("millford_w", 4, 0.0, millford_w),
        ("millford_e", 5, -1.0, millford_e),
    ];
    for (id, cluster, yard, build) in order {
        let mut plan = Plan::new(t, id, cluster, yard);
        build(&mut plan);
        let (compound, plots) = plan.finish();
        t.plots.extend(plots);
        t.obstacles.extend(compound.walls.iter().map(|w| w.obb));
        t.obstacles.extend(
            compound
                .pieces
                .iter()
                .filter(|p| !matches!(p.item, Item::Prop(PropKind::WoodenFence)))
                .map(Piece::obb),
        );
        t.compounds.push(compound);
    }
}

fn compound<'t>(t: &'t Terrain, site_id: &str) -> Option<&'t Compound> {
    t.compounds.iter().find(|c| c.site_id == site_id)
}

/// Capture point of `site_id`: the centre of its compound's inner ring (site centre otherwise).
pub(super) fn capture_point(t: &Terrain, site_id: &str) -> Vec2 {
    compound(t, site_id).map_or_else(|| site(site_id).center, |c| c.capture)
}

/// Gameplay slots of the compound at `site_id` (empty for unknown ids).
pub(super) fn compound_slots(t: &Terrain, site_id: &str) -> CompoundSlots {
    compound(t, site_id)
        .map(|c| c.slots.clone())
        .unwrap_or_default()
}

/// Emit every compound wall as a world brush and keep scatter out of the inner yards.
pub(super) fn emit_brushes(t: &Terrain, out: &mut String, keep_out: &mut Vec<(Vec2, f32)>) {
    let _ = writeln!(out, "// capture-site compounds");
    for c in &t.compounds {
        for w in &c.walls {
            super::push_ground_wall(t, out, &w.obb, w.height, w.style.shaders());
        }
        keep_out.push((c.capture, 560.0));
        tracing::debug!(site = c.site_id, cover_600 = c.cover_600, "compound cover");
    }
}

fn r1(v: f32) -> f32 {
    (v * 10.0).round() / 10.0
}

/// Every compound piece instance plus furnished interiors.
pub(super) fn compound_instances(t: &Terrain, prop_glbs: &[(String, Vec<u8>)]) -> Vec<EgwInstance> {
    let mut out = Vec::new();
    for c in &t.compounds {
        for piece in &c.pieces {
            let item = piece.item;
            let obb = piece.obb();
            let ground = Plan::samples(&obb, 1)
                .map(|q| t.height.sample(q.x, q.y))
                .fold(f32::INFINITY, f32::min);
            let mut pitch = 0.0f32;
            let mut z = ground - 1.0;
            if item.is_segment() {
                let half = item.half().x;
                let d = Vec2::from_angle(piece.yaw_deg.to_radians());
                let (q0, q1) = (piece.p - d * half, piece.p + d * half);
                let (h0, h1) = (t.height.sample(q0.x, q0.y), t.height.sample(q1.x, q1.y));
                let hm = t.height.sample(piece.p.x, piece.p.y);
                pitch = -(h1 - h0).atan2(2.0 * half).to_degrees();
                z = (0.5 * (h0 + h1)).min(hm) - 3.5;
            }
            let (lift, step) = match item {
                Item::Stock(m) => (m.ground_offset, m.bounds.1[2] - m.bounds.0[2]),
                Item::Prop(PropKind::SupplyCrate) => (0.0, 36.0),
                _ => (0.0, 0.0),
            };
            let lod_models = match item {
                Item::Prop(k) => k
                    .lod1_path()
                    .map(|lod1| {
                        vec![
                            EgwLodEntry {
                                max_distance: 2_000.0,
                                model_path: k.path(),
                            },
                            EgwLodEntry {
                                max_distance: 40_000.0,
                                model_path: lod1,
                            },
                        ]
                    })
                    .unwrap_or_default(),
                _ => Vec::new(),
            };
            for k in 0..piece.stack {
                let jitter = if k == 0 {
                    0.0
                } else {
                    f32::from(k) * 7.0 - 3.0
                };
                out.push(EgwInstance {
                    model_path: item.path(),
                    origin: [
                        r1(piece.p.x),
                        r1(piece.p.y),
                        r1(z + lift + step * f32::from(k)),
                    ],
                    angles_deg: [
                        r1(pitch),
                        r1((piece.yaw_deg + jitter).rem_euclid(360.0)),
                        0.0,
                    ],
                    scale: 1.0,
                    hlod_cluster: None,
                    // Hedgerows block sight in the occlusion system.
                    gameplay_occluder: matches!(
                        item,
                        Item::Prop(PropKind::Hedgerow | PropKind::HedgerowGap)
                    ),
                    portal_area: -1,
                    lod_models: lod_models.clone(),
                });
            }
        }
    }
    out.extend(furnish_interiors(t, prop_glbs));
    out
}
