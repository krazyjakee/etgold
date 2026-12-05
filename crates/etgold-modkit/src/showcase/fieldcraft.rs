//! Iron Valley fieldcraft: breaks the open valley floor into `1,500–3,000`-unit "rooms".
//!
//! A gently rotated, jittered parcel lattice (`~1,850` units) covers the playable valley. Each
//! parcel is either a **wood** (filled edge-to-edge with trees by `scatter`, so woods have crisp
//! straight edges with a bush skirt) or a **field room**. Boundaries between field rooms become
//! hedgerows, waist-high dry-stone walls (world brushes) or tree belts; every barrier run is at
//! most `~1,000` units long and is followed by a `360–460`-unit gap, so tanks and cars can always
//! cross country. Roads get lane hedges / walls / belts set back from the verge plus small
//! roadside cover (ruined wall stubs, log piles, boulders, bush clumps), and plowed fields get
//! hedged or walled perimeters. Field rooms receive interior cover features (copses, haystacks,
//! ruined walls, log piles, boulders, a field tree).
//!
//! Everything stays clear of roads, the river channel and its crossings, bridges, site pads,
//! compounds, strongpoints, plots and obstacles. The plan is a pure function of the terrain:
//! `scatter` turns it into prop instances (filtered against spawn / pad keep-outs) and
//! `push_field_walls` emits the wall brushes.

use std::collections::HashMap;
use std::sync::OnceLock;

use glam::Vec2;

use super::scatter::forest_mask;
use super::terrain::{
    Obb, RIVER_CLEARANCE, SiteKind, Terrain, playable_bounds, river_carve_weight, river_x, sites,
};
use crate::noise::{hash_u32, hash2_unit};

/// Nominal parcel (room) size.
const PARCEL: f32 = 1_850.0;
/// Node jitter as a fraction of [`PARCEL`] (keeps every parcel quad convex).
const PARCEL_JITTER: f32 = 0.21;
/// Lattice rotation so field boundaries never align with the world axes.
const LATTICE_YAW: f32 = 0.23;
/// Lattice half-size in parcels (covers the rotated playable square).
const LATTICE_N: i32 = 16;
/// Forest-mask threshold above which a parcel becomes a wood.
const WOOD_THRESHOLD: f32 = 0.30;

/// Length of one `hedgerow` prop segment (local `X`).
pub(super) const HEDGE_LEN: f32 = 512.0;
/// Half depth of a hedgerow (local `Y`).
pub(super) const HEDGE_HALF_DEPTH: f32 = 48.0;
/// Visible height of the dry-stone field walls, below ET's jump apex (vaultable).
pub(super) const WALL_HEIGHT: f32 = 40.0;
const WALL_HALF_THICK: f32 = 12.0;
/// Vehicle gap between barrier runs.
const GAP_MIN: f32 = 300.0;
const GAP_MAX: f32 = 400.0;
/// Set-back of lane hedges from the road edge.
const ROAD_LINE_OFFSET: f32 = 250.0;
/// Clearance around capture sites / compounds for props and for solid walls.
const SITE_CLEAR: f32 = 1_150.0;
const SITE_CLEAR_WALLS: f32 = 1_450.0;

/// Barrier type of one boundary line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LineKind {
    Hedge,
    Wall,
    Belt,
}

/// One hedgerow segment (`HEDGE_LEN` long, centred on `c`, running along `dir`).
#[derive(Debug, Clone, Copy)]
pub(super) struct HedgePiece {
    pub(super) c: Vec2,
    pub(super) dir: Vec2,
    /// Gate / gap variant (infantry gap inside the segment).
    pub(super) gate: bool,
    pub(super) hash: u32,
}

/// Interior / roadside cover feature kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FeatureKind {
    Copse,
    Haystacks,
    RuinedWall,
    LogPile,
    FieldTree,
    Boulders,
    BushClump,
}

/// One cover feature: anchor, facing (unit, along the nearest line / road) and kind.
#[derive(Debug, Clone, Copy)]
pub(super) struct Feature {
    pub(super) p: Vec2,
    pub(super) dir: Vec2,
    pub(super) kind: FeatureKind,
    pub(super) hash: u32,
}

struct Parcel {
    quad: [Vec2; 4],
    wood: bool,
}

/// Field-boundary plan shared by scatter (props) and the map source (wall brushes).
pub(super) struct FieldPlan {
    pub(super) hedges: Vec<HedgePiece>,
    /// Wall bricks (footprint OBBs).
    pub(super) walls: Vec<Obb>,
    /// Trees in tree belts and at hedge ends (`(pos, hash)`).
    pub(super) belt_trees: Vec<(Vec2, u32)>,
    /// Bushes along wood edges and between belt trees.
    pub(super) skirt_bushes: Vec<(Vec2, u32)>,
    pub(super) features: Vec<Feature>,
    parcels: HashMap<(i32, i32), Parcel>,
    blockers: HashMap<(i32, i32), Vec<Obb>>,
}

const BLOCK_CELL: f32 = 512.0;

fn cell_of(p: Vec2) -> (i32, i32) {
    (
        (p.x / BLOCK_CELL).floor() as i32,
        (p.y / BLOCK_CELL).floor() as i32,
    )
}

impl FieldPlan {
    /// Whether `p` lies inside a wood parcel.
    pub(super) fn is_wood(&self, p: Vec2) -> bool {
        let l = rot(p, -LATTICE_YAW) / PARCEL;
        let (i0, j0) = (l.x.floor() as i32, l.y.floor() as i32);
        for dj in -1..=1 {
            for di in -1..=1 {
                if let Some(parcel) = self.parcels.get(&(i0 + di, j0 + dj))
                    && in_quad(&parcel.quad, p)
                {
                    return parcel.wood;
                }
            }
        }
        false
    }

    /// Whether a footprint of radius `r` at `p` would overlap a hedge or wall.
    pub(super) fn blocked(&self, p: Vec2, r: f32) -> bool {
        let (cx, cy) = cell_of(p);
        for dy in -1..=1 {
            for dx in -1..=1 {
                if let Some(list) = self.blockers.get(&(cx + dx, cy + dy))
                    && list.iter().any(|o| o.contains(p, r))
                {
                    return true;
                }
            }
        }
        false
    }

    fn add_blocker(&mut self, obb: Obb) {
        let reach = obb.half.length();
        let lo = cell_of(obb.c - Vec2::splat(reach));
        let hi = cell_of(obb.c + Vec2::splat(reach));
        for cy in lo.1..=hi.1 {
            for cx in lo.0..=hi.0 {
                self.blockers.entry((cx, cy)).or_default().push(obb);
            }
        }
    }
}

fn rot(p: Vec2, a: f32) -> Vec2 {
    let (s, c) = a.sin_cos();
    Vec2::new(p.x * c - p.y * s, p.x * s + p.y * c)
}

fn unit(h: u32) -> f32 {
    (h >> 8) as f32 / (1u32 << 24) as f32
}

fn in_quad(q: &[Vec2; 4], p: Vec2) -> bool {
    let mut sign = 0.0f32;
    for k in 0..4 {
        let a = q[k];
        let b = q[(k + 1) % 4];
        let c = (b - a).perp_dot(p - a);
        if c.abs() < 1e-3 {
            continue;
        }
        if sign == 0.0 {
            sign = c.signum();
        } else if c.signum() != sign {
            return false;
        }
    }
    true
}

fn node(i: i32, j: i32) -> Vec2 {
    let jx = (hash2_unit(i, j, 0xf1e1) - 0.5) * 2.0 * PARCEL_JITTER;
    let jy = (hash2_unit(i, j, 0xf1e2) - 0.5) * 2.0 * PARCEL_JITTER;
    rot(
        Vec2::new((i as f32 + jx) * PARCEL, (j as f32 + jy) * PARCEL),
        LATTICE_YAW,
    )
}

/// Placement guard: roads, river, pads, sites, crossings, bridges, plots, fields.
struct Guard<'a> {
    t: &'a Terrain,
    lo: Vec2,
    hi: Vec2,
    sites: Vec<(Vec2, f32)>,
}

impl Guard<'_> {
    fn new(t: &Terrain) -> Guard<'_> {
        let (lo, hi) = playable_bounds();
        let sites = sites()
            .iter()
            .map(|s| {
                let r = match s.kind {
                    SiteKind::AxisHq | SiteKind::AlliesHq => s.half.length() + 250.0,
                    _ => s.half.length().max(SITE_CLEAR),
                };
                (s.center, r)
            })
            .collect();
        Guard { t, lo, hi, sites }
    }

    /// Whether barrier / cover geometry may stand at `p`.
    ///
    /// `road_margin`: minimum clearance from the nearest road edge; `field_margin`: keep this far
    /// outside plowed / pasture fields (`None`: ignore fields); `site_pad`: extra clearance (may
    /// be negative) added to the per-site radius.
    fn ok(&self, p: Vec2, road_margin: f32, field_margin: Option<f32>, site_pad: f32) -> bool {
        let t = self.t;
        if p.x < self.lo.x + 500.0
            || p.y < self.lo.y + 500.0
            || p.x > self.hi.x - 500.0
            || p.y > self.hi.y - 500.0
        {
            return false;
        }
        if t.road_clear.sample(p.x, p.y) < road_margin || t.pad.sample(p.x, p.y) > 0.12 {
            return false;
        }
        if river_carve_weight(p.x, p.y) > 0.0
            || (p.x - river_x(p.y)).abs() < RIVER_CLEARANCE + 160.0
        {
            return false;
        }
        if t.height.normal(p.x, p.y).z < 0.86 {
            return false;
        }
        if self
            .sites
            .iter()
            .any(|&(c, r)| (p - c).length() < r + site_pad)
        {
            return false;
        }
        if t.strongpoints
            .iter()
            .any(|s| (p - s.center).length() < 700.0)
        {
            return false;
        }
        if t.crossings
            .iter()
            .any(|c| (p - c.center).length() < c.half_width + 520.0)
        {
            return false;
        }
        if t.bridges.iter().any(|b| {
            let mid = (b.a + b.b) * 0.5;
            (p - mid).length() < (b.b - b.a).length() * 0.5 + 650.0
        }) {
            return false;
        }
        if t.plots.iter().any(|pl| pl.obb().contains(p, 140.0))
            || t.obstacles.iter().any(|o| o.contains(p, 110.0))
            || t.craters
                .iter()
                .any(|c| (c.center - p).length() < c.radius + 40.0)
        {
            return false;
        }
        if let Some(m) = field_margin
            && t.fields.iter().any(|f| f.obb.contains(p, m))
        {
            return false;
        }
        true
    }
}

/// Arc-length parametrised polyline.
struct Arc {
    pts: Vec<Vec2>,
    cum: Vec<f32>,
}

impl Arc {
    fn new(pts: Vec<Vec2>) -> Self {
        let mut cum = Vec::with_capacity(pts.len());
        let mut acc = 0.0;
        for (k, p) in pts.iter().enumerate() {
            if k > 0 {
                acc += (*p - pts[k - 1]).length();
            }
            cum.push(acc);
        }
        Self { pts, cum }
    }

    fn len(&self) -> f32 {
        self.cum.last().copied().unwrap_or(0.0)
    }

    fn at(&self, s: f32) -> Vec2 {
        let n = self.pts.len();
        if n == 0 {
            return Vec2::ZERO;
        }
        let s = s.clamp(0.0, self.len());
        let k = self.cum.partition_point(|&c| c < s).clamp(1, n.max(2) - 1);
        if n == 1 {
            return self.pts[0];
        }
        let (a, b) = (self.pts[k - 1], self.pts[k]);
        let seg = (self.cum[k] - self.cum[k - 1]).max(1e-4);
        a + (b - a) * ((s - self.cum[k - 1]) / seg).clamp(0.0, 1.0)
    }
}

struct Builder<'a> {
    g: Guard<'a>,
    plan: FieldPlan,
}

impl Builder<'_> {
    /// Lay a barrier line of `kind` along `arc`, broken by vehicle gaps.
    fn lay(&mut self, arc: &Arc, kind: LineKind, salt: u32, road_margin: f32, field: Option<f32>) {
        let len = arc.len();
        if len < 300.0 {
            return;
        }
        let site_pad = if kind == LineKind::Wall {
            SITE_CLEAR_WALLS - SITE_CLEAR
        } else {
            0.0
        };
        // Contiguous usable runs (32-unit samples, also probing both faces of the line).
        let step = 32.0;
        let n = (len / step).ceil() as usize;
        let mut runs: Vec<(f32, f32)> = Vec::new();
        let mut start: Option<f32> = None;
        for k in 0..=n {
            let s = (k as f32 * step).min(len);
            let p = arc.at(s);
            let tan = (arc.at((s + 16.0).min(len)) - arc.at((s - 16.0).max(0.0)))
                .try_normalize()
                .unwrap_or(Vec2::X);
            let side = tan.perp() * 64.0;
            let ok = self.g.ok(p, road_margin, field, site_pad)
                && self.g.ok(p + side, road_margin - 64.0, field, site_pad)
                && self.g.ok(p - side, road_margin - 64.0, field, site_pad);
            match (ok, start) {
                (true, None) => start = Some(s),
                (false, Some(s0)) => {
                    runs.push((s0, s - step));
                    start = None;
                }
                _ => {}
            }
        }
        if let Some(s0) = start {
            runs.push((s0, len));
        }
        for (ri, (s0, s1)) in runs.into_iter().enumerate() {
            let mut h = hash_u32(salt ^ (ri as u32).wrapping_mul(0x85eb_ca6b));
            let mut s = s0 + unit(h) * 200.0;
            loop {
                h = hash_u32(h ^ 0x9e37_79b9);
                let want = match kind {
                    LineKind::Hedge => {
                        if unit(h) < 0.35 {
                            HEDGE_LEN
                        } else {
                            2.0 * HEDGE_LEN
                        }
                    }
                    LineKind::Wall => 520.0 + unit(h ^ 0x11) * 420.0,
                    LineKind::Belt => 620.0 + unit(h ^ 0x22) * 420.0,
                };
                let avail = s1 - s;
                let run = match kind {
                    LineKind::Hedge => {
                        if avail >= want {
                            want
                        } else if avail >= HEDGE_LEN {
                            HEDGE_LEN
                        } else {
                            break;
                        }
                    }
                    _ => {
                        if avail < 256.0 {
                            break;
                        }
                        want.min(avail)
                    }
                };
                self.emit(arc, kind, s, s + run, h);
                s += run + GAP_MIN + unit(h ^ 0x33) * (GAP_MAX - GAP_MIN);
            }
        }
    }

    fn emit(&mut self, arc: &Arc, kind: LineKind, s0: f32, s1: f32, h: u32) {
        let chord = |a: f32, b: f32| {
            let (pa, pb) = (arc.at(a), arc.at(b));
            (
                (pa + pb) * 0.5,
                (pb - pa).try_normalize().unwrap_or(Vec2::X),
            )
        };
        match kind {
            LineKind::Hedge => {
                let pieces = ((s1 - s0) / HEDGE_LEN).round().max(1.0) as usize;
                for k in 0..pieces {
                    let a = s0 + k as f32 * HEDGE_LEN;
                    let (c, dir) = chord(a, a + HEDGE_LEN);
                    let hk = hash_u32(h ^ (k as u32 + 7).wrapping_mul(0x27d4_eb2d));
                    self.plan.hedges.push(HedgePiece {
                        c,
                        dir,
                        gate: unit(hk) < 0.12,
                        hash: hk,
                    });
                    self.plan.add_blocker(Obb::new(
                        c,
                        Vec2::new(HEDGE_LEN * 0.5, HEDGE_HALF_DEPTH),
                        dir.y.atan2(dir.x),
                    ));
                }
                // Hedgerow standards framing the gaps.
                for (end, sgn, salt) in [(s0, -1.0f32, 0x51u32), (s1, 1.0, 0x52)] {
                    if unit(hash_u32(h ^ salt)) < 0.22 {
                        let (_, dir) = chord(s0, s1);
                        let p = arc.at(end) + dir * sgn * 96.0;
                        self.plan.belt_trees.push((p, hash_u32(h ^ salt ^ 0xabc)));
                    }
                }
            }
            LineKind::Wall => {
                let mut s = s0;
                let mut k = 0u32;
                while s1 - s >= 96.0 {
                    let hk = hash_u32(h ^ k.wrapping_mul(0x1656_67b1));
                    let brick = (224.0 + unit(hk) * 128.0).min(s1 - s);
                    let (c, dir) = chord(s, s + brick);
                    self.plan.walls.push(Obb::new(
                        c,
                        Vec2::new(brick * 0.5, WALL_HALF_THICK),
                        dir.y.atan2(dir.x),
                    ));
                    self.plan.add_blocker(Obb::new(
                        c,
                        Vec2::new(brick * 0.5, WALL_HALF_THICK + 8.0),
                        dir.y.atan2(dir.x),
                    ));
                    // Occasional crumbled breach (infantry gap).
                    s += brick
                        + if unit(hk ^ 0x77) < 0.12 {
                            40.0 + unit(hk ^ 0x78) * 32.0
                        } else {
                            0.0
                        };
                    k += 1;
                }
            }
            LineKind::Belt => {
                let mut s = s0 + 40.0;
                let mut k = 0u32;
                while s < s1 - 40.0 {
                    let hk = hash_u32(h ^ k.wrapping_mul(0x2c1b_3c6d) ^ 0xbe17);
                    let (_, dir) = chord((s - 20.0).max(s0), (s + 20.0).min(s1));
                    let jitter = dir.perp() * ((unit(hk) - 0.5) * 70.0);
                    self.plan.belt_trees.push((arc.at(s) + jitter, hk));
                    let gap = 270.0 + unit(hk ^ 0x5) * 90.0;
                    if unit(hk ^ 0x6) < 0.8 {
                        let q =
                            arc.at(s + gap * 0.5) + dir.perp() * ((unit(hk ^ 0x7) - 0.5) * 90.0);
                        self.plan.skirt_bushes.push((q, hk ^ 0x0b05));
                    }
                    s += gap;
                    k += 1;
                }
            }
        }
    }
}

static PLAN: OnceLock<FieldPlan> = OnceLock::new();

/// The (cached) Iron Valley field plan for terrain `t`.
pub(super) fn plan(t: &Terrain) -> &'static FieldPlan {
    PLAN.get_or_init(|| build_plan(t))
}

fn build_plan(t: &Terrain) -> FieldPlan {
    let mut b = Builder {
        g: Guard::new(t),
        plan: FieldPlan {
            hedges: Vec::new(),
            walls: Vec::new(),
            belt_trees: Vec::new(),
            skirt_bushes: Vec::new(),
            features: Vec::new(),
            parcels: HashMap::new(),
            blockers: HashMap::new(),
        },
    };
    let n = LATTICE_N;
    let village_sites: Vec<Vec2> = sites()
        .iter()
        .filter(|s| matches!(s.kind, SiteKind::Village | SiteKind::Farm | SiteKind::Town))
        .map(|s| s.center)
        .collect();

    // 1. Parcels and their land use.
    for j in -n..n {
        for i in -n..n {
            let quad = [
                node(i, j),
                node(i + 1, j),
                node(i + 1, j + 1),
                node(i, j + 1),
            ];
            let c = (quad[0] + quad[1] + quad[2] + quad[3]) * 0.25;
            let f = forest_mask(c.x, c.y);
            let h = hash_u32((i as u32).wrapping_mul(0x9e37) ^ (j as u32).wrapping_mul(0x85eb));
            let wood = f > WOOD_THRESHOLD || (f > 0.05 && unit(h) < 0.07);
            b.plan.parcels.insert((i, j), Parcel { quad, wood });
        }
    }
    let wood_at =
        |plan: &FieldPlan, i: i32, j: i32| plan.parcels.get(&(i, j)).is_some_and(|p| p.wood);

    // 2. Plowed / pasture field perimeters (hedged or walled, with a gate gap).
    for (fi, field) in t.fields.iter().enumerate() {
        let h = hash_u32(fi as u32 ^ 0x00f1_e1d0);
        let kind = match unit(h) {
            u if u < 0.5 => Some(LineKind::Hedge),
            u if u < 0.82 => Some(LineKind::Wall),
            _ => None,
        };
        let Some(kind) = kind else { continue };
        let o = field.obb;
        let v = o.u.perp();
        let ex = o.u * (o.half.x + 72.0);
        let ey = v * (o.half.y + 72.0);
        let corners = [o.c - ex - ey, o.c + ex - ey, o.c + ex + ey, o.c - ex + ey];
        for k in 0..4 {
            let arc = Arc::new(vec![corners[k], corners[(k + 1) % 4]]);
            b.lay(
                &arc,
                kind,
                h ^ (k as u32 + 1).wrapping_mul(0x3c6e_f372),
                140.0,
                None,
            );
        }
    }

    // 3. Lane hedges / walls / belts along every road, set back from the verge.
    for (ri, road) in t.roads.iter().enumerate() {
        for side in [-1.0f32, 1.0] {
            let off = road.half_width + ROAD_LINE_OFFSET;
            let pts: Vec<Vec2> = (0..road.points.len())
                .map(|i| road.points[i] + road.tangent(i).perp() * side * off)
                .collect();
            // Split into ~1,600-unit stretches with their own treatment.
            let arc = Arc::new(pts);
            let total = arc.len();
            let mut s = 0.0;
            let mut k = 0u32;
            while s < total {
                let h = hash_u32(
                    ((ri as u32) << 20) ^ (side > 0.0) as u32 ^ k.wrapping_mul(0x632b_e5ab),
                );
                let stretch = 1_400.0 + unit(h) * 600.0;
                let e = (s + stretch).min(total);
                let kind = match unit(h ^ 0x44) {
                    u if u < 0.5 => Some(LineKind::Hedge),
                    u if u < 0.7 => Some(LineKind::Wall),
                    u if u < 0.84 => Some(LineKind::Belt),
                    _ => None,
                };
                if let Some(kind) = kind {
                    let sub: Vec<Vec2> = {
                        let m = ((e - s) / 32.0).ceil().max(1.0) as usize;
                        (0..=m)
                            .map(|q| arc.at(s + (e - s) * q as f32 / m as f32))
                            .collect()
                    };
                    b.lay(&Arc::new(sub), kind, h, ROAD_LINE_OFFSET - 70.0, Some(60.0));
                }
                s = e;
                k += 1;
            }
            // Roadside cover between the carriageway and the lane line.
            let mut i = 4;
            let mut k = 0u32;
            while i < road.points.len() {
                let h = hash_u32(
                    (ri as u32).wrapping_mul(0x51ed_270b) ^ k ^ (((side > 0.0) as u32) << 30),
                );
                if unit(h) < 0.6 {
                    let tan = road.tangent(i);
                    let p = road.points[i]
                        + tan.perp() * side * (road.half_width + 120.0 + unit(h ^ 3) * 50.0);
                    if b.g.ok(p, 90.0, Some(40.0), -350.0) {
                        let kind = match unit(h ^ 0x99) {
                            u if u < 0.2 => FeatureKind::RuinedWall,
                            u if u < 0.42 => FeatureKind::LogPile,
                            u if u < 0.7 => FeatureKind::Boulders,
                            _ => FeatureKind::BushClump,
                        };
                        b.plan.features.push(Feature {
                            p,
                            dir: tan,
                            kind,
                            hash: h,
                        });
                    }
                }
                i += 8 + (h % 3) as usize;
                k += 1;
            }
        }
    }

    // 4. Lattice field boundaries (rooms), wood edges and room interiors.
    for j in -n..=n {
        for i in -n..=n {
            for (horizontal, a, bnode) in [
                (true, node(i, j), node(i + 1, j)),
                (false, node(i, j), node(i, j + 1)),
            ] {
                let (w0, w1) = if horizontal {
                    (wood_at(&b.plan, i, j - 1), wood_at(&b.plan, i, j))
                } else {
                    (wood_at(&b.plan, i - 1, j), wood_at(&b.plan, i, j))
                };
                let h = hash_u32(
                    (i as u32).wrapping_mul(0x2545_f491)
                        ^ (j as u32).wrapping_mul(0x9e37_79b9)
                        ^ horizontal as u32,
                );
                // Field boundaries bend once (old enclosure lines are never ruler-straight).
                let bend =
                    (bnode - a).perp().normalize_or_zero() * ((unit(h ^ 0x5eed) - 0.5) * 260.0);
                let arc = Arc::new(vec![a, (a + bnode) * 0.5 + bend, bnode]);
                if w0 && w1 {
                    continue;
                }
                if w0 != w1 {
                    // Bush skirt on the field side of a wood edge.
                    let dir = (bnode - a).normalize_or_zero();
                    let mut out_n = dir.perp();
                    let probe = (a + bnode) * 0.5 + out_n * 200.0;
                    if b.plan.is_wood(probe) {
                        out_n = -out_n;
                    }
                    let len = arc.len();
                    let mut s = 80.0;
                    let mut k = 0u32;
                    while s < len - 80.0 {
                        let hk = hash_u32(h ^ k.wrapping_mul(0x7feb_352d));
                        if unit(hk) < 0.4 {
                            let p = arc.at(s) + out_n * (70.0 + unit(hk ^ 1) * 60.0);
                            if b.g.ok(p, 120.0, Some(40.0), -300.0) {
                                b.plan.skirt_bushes.push((p, hk));
                            }
                        }
                        s += 150.0 + unit(hk ^ 2) * 70.0;
                        k += 1;
                    }
                    continue;
                }
                let near_village = village_sites
                    .iter()
                    .map(|c| (*c - (a + bnode) * 0.5).length())
                    .fold(f32::INFINITY, f32::min)
                    < 4_000.0;
                let wall_p = if near_village { 0.42 } else { 0.2 };
                let kind = match unit(h) {
                    u if u < wall_p => Some(LineKind::Wall),
                    u if u < wall_p + 0.08 => Some(LineKind::Belt),
                    u if u < 0.92 => Some(LineKind::Hedge),
                    _ => None,
                };
                if let Some(kind) = kind {
                    b.lay(&arc, kind, h, 380.0, Some(120.0));
                }
            }
        }
    }
    for j in -n..n {
        for i in -n..n {
            let Some(parcel) = b.plan.parcels.get(&(i, j)) else {
                continue;
            };
            if parcel.wood {
                continue;
            }
            let quad = parcel.quad;
            let c = (quad[0] + quad[1] + quad[2] + quad[3]) * 0.25;
            let along = (quad[1] - quad[0]).normalize_or_zero();
            let mut placed = 0;
            // Slots: towards each corner, the centre, and the midpoints of two opposite edges.
            for k in 0..7u32 {
                let h = hash_u32(
                    (i as u32).wrapping_mul(0x68e3_1da4) ^ (j as u32).wrapping_mul(0xb529_7a4d) ^ k,
                );
                let p = match k {
                    0..=3 => c + (quad[k as usize] - c) * (0.38 + unit(h ^ 0x1) * 0.14),
                    4 => c,
                    5 => c + ((quad[0] + quad[1]) * 0.5 - c) * 0.55,
                    _ => c + ((quad[2] + quad[3]) * 0.5 - c) * 0.55,
                };
                if placed >= 4 || !b.g.ok(p, 220.0, Some(80.0), -250.0) || b.plan.blocked(p, 200.0)
                {
                    continue;
                }
                let kind = match unit(h) {
                    u if u < 0.26 => FeatureKind::Copse,
                    u if u < 0.4 => FeatureKind::Haystacks,
                    u if u < 0.5 => FeatureKind::RuinedWall,
                    u if u < 0.64 => FeatureKind::LogPile,
                    u if u < 0.76 => FeatureKind::Boulders,
                    u if u < 0.87 => FeatureKind::FieldTree,
                    _ => continue,
                };
                b.plan.features.push(Feature {
                    p,
                    dir: along,
                    kind,
                    hash: h,
                });
                placed += 1;
            }
        }
    }
    tracing::info!(
        hedges = b.plan.hedges.len(),
        wall_bricks = b.plan.walls.len(),
        belt_trees = b.plan.belt_trees.len(),
        skirt_bushes = b.plan.skirt_bushes.len(),
        features = b.plan.features.len(),
        "iron_valley fieldcraft plan"
    );
    b.plan
}

/// Emit every dry-stone field wall brick as one world brush: rubble-stone faces under a dressed
/// capstone top. Returns the emitted wall OBBs so gameplay spawn placement keeps clear of them.
pub(super) fn push_field_walls(t: &Terrain, out: &mut String) -> Vec<Obb> {
    let shaders = (super::BRIDGE_STONE.0, super::FIELD_WALL.1);
    let walls = &plan(t).walls;
    for obb in walls {
        super::push_ground_wall(t, out, obb, WALL_HEIGHT, shaders);
    }
    walls.clone()
}
