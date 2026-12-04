//! Iron Valley river structures: road bridges (with the destructible Millford span), permanent
//! footbridges, the walkable weir crest, the wrecked rail bridge, stone towpath ledges under the
//! road bridges, cover on the bridge decks and optional engineer-built assault footbridges.
//!
//! Everything is derived from the terrain API (`t.bridges`, `t.crossings`, heights) so it
//! follows any reshaping of the river: spans are found by probing the terrain across the
//! channel, never from fixed coordinates.

use std::fmt::Write as _;

use etgold_bsp::EgwInstance;
use glam::{Vec2, Vec3};

use super::props::{MODEL_DIR, PropKind};
use super::stock::{self, StockModel};
use super::terrain::{
    Bridge, Crossing, CrossingKind, FLOODPLAIN_Z, RIVER_BED_Z, RIVER_WATER_Z, Terrain, river_x,
};
use super::{BRIDGE_DECK, BRIDGE_STONE, fmt_axis, fmt_f, origin_str, push_entity, push_obb_brush};
use crate::glb::{GeoAccum, GlbBuilder};

/// Timber footbridge surfaces `(deck top, sides)`.
const TIMBER: (&str, &str) = ("textures/town_wood/wood_c01", "textures/wood/wood_c01");
/// Riveted steel of the wrecked rail bridge `(deck top, sides)`.
const STEEL: (&str, &str) = (
    "textures/metal_misc/diamond_c_01b",
    "textures/factory_sd/metal_wall1",
);
/// Concrete weir / quay surfaces.
const WEIR: (&str, &str) = (
    "textures/miltary_wall/concrete_m01",
    "textures/castle_wall/castle_c17",
);

/// Objective id of the destructible Millford highway span.
pub(super) const MILLFORD_BRIDGE_ID: &str = "millford_bridge";
const MILLFORD_REGION: &str = "millford";
const BRIDGE_MODEL_INTACT: &str = "millford_bridge_span";
const BRIDGE_MODEL_DESTROYED: &str = "millford_bridge_span_destroyed";
/// Deck slab thickness and parapet size of the road bridges.
const DECK_THICK: f32 = 40.0;
const PARAPET_THICK: f32 = 24.0;
const PARAPET_HEIGHT: f32 = 48.0;

/// Whether `b` carries the highway through Millford (the destructible objective span).
pub(super) fn is_objective_bridge(t: &Terrain, b: &Bridge) -> bool {
    t.roads
        .iter()
        .find(|r| r.name == "highway")
        .is_some_and(|r| r.points.iter().any(|p| (*p - b.a).length() < 1.0))
}

/// Where the deck centre line crosses the river centre line (the pier position).
fn river_crossing_point(b: &Bridge) -> Vec2 {
    let len = (b.b - b.a).length();
    let n = (len / 8.0).ceil().max(1.0) as usize;
    (0..=n)
        .map(|k| b.a + (b.b - b.a) * (k as f32 / n as f32))
        .min_by(|p, q| {
            (p.x - river_x(p.y))
                .abs()
                .total_cmp(&(q.x - river_x(q.y)).abs())
        })
        .unwrap_or(b.pier)
}

/// Destructible middle span of a road bridge: `(local x half-extent)`; the remaining end
/// stubs stay permanent world brushes on the abutments.
fn objective_half_span(b: &Bridge) -> f32 {
    let half = (b.b - b.a).length() * 0.5;
    let stub = (half * 0.3).clamp(128.0, 320.0);
    (half - stub).max(half * 0.4)
}

/// Oriented brush with an arbitrary right-handed orthonormal basis (`axes`), textured like
/// [`push_obb_brush`] (caps follow the box, sides run along the face at ET's 0.5 scale).
fn push_axes_brush(out: &mut String, center: Vec3, axes: [Vec3; 3], half: Vec3, sh: (&str, &str)) {
    let [u, v, z] = axes;
    let faces = [
        (u * half.x, v, z),
        (-u * half.x, z, v),
        (v * half.y, z, u),
        (-v * half.y, u, z),
        (z * half.z, u, v),
        (-z * half.z, v, u),
    ];
    out.push_str("{\n");
    for (offset, t1, t2) in faces {
        let p0 = center + offset;
        let p1 = p0 + t2 * 64.0;
        let p2 = p0 + t1 * 64.0;
        let n = offset.normalize_or_zero();
        let (shader, tu, tv) = if n.z.abs() > 0.5 {
            (sh.0, u, -v)
        } else {
            (sh.1, Vec3::Z.cross(n).normalize_or(u), -Vec3::Z)
        };
        let _ = writeln!(
            out,
            "( {} {} {} ) ( {} {} {} ) ( {} {} {} ) {} [ {} {} {} 0 ] [ {} {} {} 0 ] 0 0.5 0.5",
            fmt_f(p0.x),
            fmt_f(p0.y),
            fmt_f(p0.z),
            fmt_f(p1.x),
            fmt_f(p1.y),
            fmt_f(p1.z),
            fmt_f(p2.x),
            fmt_f(p2.y),
            fmt_f(p2.z),
            shader,
            fmt_axis(tu.x),
            fmt_axis(tu.y),
            fmt_axis(tu.z),
            fmt_axis(tv.x),
            fmt_axis(tv.y),
            fmt_axis(tv.z),
        );
    }
    out.push_str("}\n");
}

/// Basis of a box whose long axis runs along horizontal `dir` pitched down by `pitch` radians
/// (positive: the `+dir` end drops).
fn pitched_axes(dir: Vec2, pitch: f32) -> [Vec3; 3] {
    let d = dir.normalize_or(Vec2::X);
    let (s, c) = pitch.sin_cos();
    let x = Vec3::new(d.x * c, d.y * c, -s);
    let y = d.perp().extend(0.0);
    [x, y, x.cross(y)]
}

/// Brush spanning the 3D segment `a -> b` (centre line of its top face), `half_w` wide and
/// `thick` deep below the top.
fn push_span(out: &mut String, a: Vec3, b: Vec3, half_w: f32, thick: f32, sh: (&str, &str)) {
    let d = b - a;
    let len = d.length();
    if len < 8.0 {
        return;
    }
    let flat = Vec2::new(d.x, d.y);
    let pitch = (-d.z).atan2(flat.length());
    let axes = pitched_axes(flat, pitch);
    let center = (a + b) * 0.5 - axes[2] * (thick * 0.5);
    push_axes_brush(
        out,
        center,
        axes,
        Vec3::new(len * 0.5, half_w, thick * 0.5),
        sh,
    );
}

/// Walk from `c` along `dir` until the terrain reaches `z_min` (a bank / landing); returns the
/// distance, or `None` within `max_d`.
fn probe_bank(t: &Terrain, c: Vec2, dir: Vec2, z_min: f32, max_d: f32) -> Option<f32> {
    let mut d = 0.0;
    while d <= max_d {
        let p = c + dir * d;
        if t.height.sample(p.x, p.y) >= z_min {
            return Some(d);
        }
        d += 16.0;
    }
    None
}

/// Road bridge world brushes (deck, parapets, centre pier). The Millford span's middle section
/// is the `egw_objective`; only its abutment stubs and pier stay world brushes.
pub(super) fn push_road_bridges(t: &Terrain, out: &mut String) {
    for b in &t.bridges {
        let dir = (b.b - b.a).normalize_or_zero();
        let yaw = dir.y.atan2(dir.x);
        let len = (b.b - b.a).length();
        let mid = (b.a + b.b) * 0.5;
        let across = dir.perp();
        // Deck sections `(centre offset along dir, half length)`.
        let sections: Vec<(f32, f32)> = if is_objective_bridge(t, b) {
            let m = objective_half_span(b);
            let stub = len * 0.5 - m;
            vec![
                (-(m + stub * 0.5), stub * 0.5),
                (m + stub * 0.5, stub * 0.5),
            ]
        } else {
            vec![(0.0, len * 0.5)]
        };
        for (off, half) in sections {
            let c = mid + dir * off;
            push_obb_brush(
                out,
                c.extend(b.deck_top - DECK_THICK * 0.5),
                Vec3::new(half, b.half_width, DECK_THICK * 0.5),
                yaw,
                BRIDGE_DECK,
            );
            for side in [-1.0f32, 1.0] {
                push_obb_brush(
                    out,
                    (c + across * side * (b.half_width + PARAPET_THICK * 0.5))
                        .extend(b.deck_top + (PARAPET_HEIGHT - DECK_THICK) * 0.5),
                    Vec3::new(
                        half,
                        PARAPET_THICK * 0.5,
                        (PARAPET_HEIGHT + DECK_THICK) * 0.5,
                    ),
                    yaw,
                    BRIDGE_STONE,
                );
            }
        }
        let pier_top = b.deck_top - DECK_THICK;
        let pier_bottom = b.bed_z - 48.0;
        if pier_top > pier_bottom + 16.0 {
            let c = river_crossing_point(b);
            push_obb_brush(
                out,
                c.extend((pier_top + pier_bottom) * 0.5),
                Vec3::new(40.0, b.half_width - 32.0, (pier_top - pier_bottom) * 0.5),
                yaw,
                BRIDGE_STONE,
            );
        }
        push_towpath_ledges(t, out, b);
    }
}

/// Stone quay ledges along the towpath shelves cut into both banks under a road bridge: the
/// shelf is found by probing the terrain across the river, so any bank shape works.
fn push_towpath_ledges(t: &Terrain, out: &mut String, b: &Bridge) {
    let along_y = |y: f32| {
        let dxdy = (river_x(y + 64.0) - river_x(y - 64.0)) / 128.0;
        Vec2::new(dxdy, 1.0).normalize_or(Vec2::Y)
    };
    let y0 = river_crossing_point(b).y;
    const SEG: f32 = 112.0;
    for k in -4..4 {
        let y = y0 + (k as f32 + 0.5) * SEG;
        let c = Vec2::new(river_x(y), y);
        let flow = along_y(y);
        let across = -flow.perp();
        for side in [-1.0f32, 1.0] {
            let dir = across * side;
            // Water's edge, then the flat shelf until the bank starts to rise.
            let Some(edge) = probe_bank(t, c, dir, RIVER_WATER_Z + 2.0, 900.0) else {
                continue;
            };
            let shelf_z = t
                .height
                .sample((c + dir * (edge + 24.0)).x, (c + dir * (edge + 24.0)).y);
            if shelf_z > RIVER_WATER_Z + 22.0 {
                continue;
            }
            let mut outer = edge + 24.0;
            while outer < edge + 260.0 {
                let p = c + dir * (outer + 16.0);
                if t.height.sample(p.x, p.y) > shelf_z + 10.0 {
                    break;
                }
                outer += 16.0;
            }
            let inner = edge - 40.0;
            if outer - inner < 64.0 {
                continue;
            }
            let top = shelf_z + 4.0;
            let bottom = RIVER_BED_Z - 24.0;
            let ctr = c + dir * ((inner + outer) * 0.5);
            push_obb_brush(
                out,
                ctr.extend((top + bottom) * 0.5),
                Vec3::new((outer - inner) * 0.5, SEG * 0.5 + 1.0, (top - bottom) * 0.5),
                dir.y.atan2(dir.x),
                WEIR,
            );
        }
    }
}

/// Footbridges, weir crests and the wrecked rail bridge at `t.crossings`.
pub(super) fn push_river_structures(t: &Terrain, out: &mut String) {
    for c in &t.crossings {
        match c.kind {
            CrossingKind::Footbridge => push_footbridge(t, out, c),
            CrossingKind::Weir => push_weir(t, out, c),
            CrossingKind::WreckedRailBridge => push_wrecked_rail_bridge(t, out, c),
            CrossingKind::Ford | CrossingKind::Beach => {}
        }
    }
    push_assault_jetties(t, out);
}

/// Permanent causeway jetties from both beaches out to the ends of each assault-footbridge span
/// (stone piers with a plank walkway, flush with the span deck).
fn push_assault_jetties(t: &Terrain, out: &mut String) {
    for (c, across, deck, _) in assault_bridge_sites(t) {
        let yaw = across.y.atan2(across.x);
        for s in [-1.0f32, 1.0] {
            let dir = across * s;
            let Some(edge) = probe_bank(t, c, dir, RIVER_WATER_Z + 6.0, 800.0) else {
                continue;
            };
            let d0 = ASSAULT_HALF_LEN - 12.0;
            let d1 = edge + 64.0;
            if d1 <= d0 + 16.0 {
                continue;
            }
            let mid = c + dir * ((d0 + d1) * 0.5);
            let half = (d1 - d0) * 0.5;
            let bottom = RIVER_BED_Z - 24.0;
            push_obb_brush(
                out,
                mid.extend((deck - 8.0 + bottom) * 0.5),
                Vec3::new(half, 52.0, (deck - 8.0 - bottom) * 0.5),
                yaw,
                BRIDGE_STONE,
            );
            push_obb_brush(
                out,
                mid.extend(deck - 4.0),
                Vec3::new(half, 48.0, 4.0),
                yaw,
                TIMBER,
            );
            // Mooring bollards at the outer corners.
            for side in [-1.0f32, 1.0] {
                let p = c + dir * (d0 + 20.0) + across.perp() * side * 40.0;
                push_obb_brush(
                    out,
                    p.extend(deck + 14.0),
                    Vec3::new(7.0, 7.0, 14.0),
                    yaw,
                    TIMBER,
                );
            }
        }
    }
}

/// Landing points on both banks of a crossing (`(west, east)` distances from the centre).
fn crossing_span(t: &Terrain, c: &Crossing, z_min: f32) -> Option<(f32, f32)> {
    let w = probe_bank(t, c.center, -c.across, z_min, 1_400.0)?;
    let e = probe_bank(t, c.center, c.across, z_min, 1_400.0)?;
    Some((w, e))
}

fn push_footbridge(t: &Terrain, out: &mut String, c: &Crossing) {
    let Some((w, e)) = crossing_span(t, c, RIVER_WATER_Z + 40.0) else {
        tracing::warn!(center = ?c.center, "iron_valley footbridge: no landings found");
        return;
    };
    let a = c.center - c.across * (w + 72.0);
    let b = c.center + c.across * (e + 72.0);
    let za = t.height.sample(a.x, a.y);
    let zb = t.height.sample(b.x, b.y);
    let deck = za.max(zb) + 6.0;
    let dir = (b - a).normalize_or(Vec2::X);
    let yaw = dir.y.atan2(dir.x);
    let len = (b - a).length();
    let mid = (a + b) * 0.5;
    let side_v = dir.perp();
    const HALF_W: f32 = 56.0;
    // Plank deck.
    push_obb_brush(
        out,
        mid.extend(deck - 5.0),
        Vec3::new(len * 0.5, HALF_W, 5.0),
        yaw,
        TIMBER,
    );
    // Stringers under the deck.
    for s in [-1.0f32, 1.0] {
        push_obb_brush(
            out,
            (mid + side_v * s * (HALF_W - 10.0)).extend(deck - 18.0),
            Vec3::new(len * 0.5, 6.0, 8.0),
            yaw,
            TIMBER,
        );
    }
    // Handrails and posts.
    let posts = ((len / 112.0).round() as i32).max(2);
    for s in [-1.0f32, 1.0] {
        let rail = mid + side_v * s * (HALF_W - 3.0);
        push_obb_brush(
            out,
            rail.extend(deck + 40.0),
            Vec3::new(len * 0.5, 3.0, 2.5),
            yaw,
            TIMBER,
        );
        for k in 0..=posts {
            let p = a + dir * (len * k as f32 / posts as f32) + side_v * s * (HALF_W - 3.0);
            push_obb_brush(
                out,
                p.extend(deck + 21.0),
                Vec3::new(3.5, 3.5, 21.0),
                yaw,
                TIMBER,
            );
        }
    }
    // Trestle bents (piles + cap beam) where the deck crosses the water.
    for f in [0.33f32, 0.67] {
        let p = a + dir * (len * f);
        let ground = t.height.sample(p.x, p.y).min(RIVER_WATER_Z);
        let bottom = ground - 48.0;
        let cap = deck - 26.0;
        if cap - bottom < 24.0 {
            continue;
        }
        for s in [-1.0f32, 1.0] {
            let q = p + side_v * s * (HALF_W - 14.0);
            push_obb_brush(
                out,
                q.extend((cap + bottom) * 0.5),
                Vec3::new(7.0, 7.0, (cap - bottom) * 0.5),
                yaw,
                TIMBER,
            );
        }
        push_obb_brush(
            out,
            p.extend(cap + 0.5),
            Vec3::new(8.0, HALF_W + 6.0, 4.5),
            yaw,
            TIMBER,
        );
    }
    // Stone abutment sills tying the deck into both landings.
    for (end, z) in [(a, za), (b, zb)] {
        let top = deck - 10.0;
        push_obb_brush(
            out,
            end.extend((top + z - 40.0) * 0.5),
            Vec3::new(28.0, HALF_W + 16.0, (top - z + 40.0) * 0.5),
            yaw,
            BRIDGE_STONE,
        );
    }
}

fn push_weir(t: &Terrain, out: &mut String, c: &Crossing) {
    let Some((w, e)) = crossing_span(t, c, RIVER_WATER_Z + 24.0) else {
        tracing::warn!(center = ?c.center, "iron_valley weir: no banks found");
        return;
    };
    let a = c.center - c.across * (w + 48.0);
    let b = c.center + c.across * (e + 48.0);
    let dir = (b - a).normalize_or(Vec2::X);
    let yaw = dir.y.atan2(dir.x);
    let len = (b - a).length();
    let mid = (a + b) * 0.5;
    let flow = dir.perp();
    let crest = RIVER_WATER_Z + 6.0;
    let bottom = RIVER_BED_Z - 48.0;
    // Walkable crest (96 wide), stepped downstream apron and two cutwater piers at the banks.
    push_obb_brush(
        out,
        mid.extend((crest + bottom) * 0.5),
        Vec3::new(len * 0.5, 48.0, (crest - bottom) * 0.5),
        yaw,
        WEIR,
    );
    let apron = RIVER_WATER_Z - 22.0;
    push_obb_brush(
        out,
        (mid - flow * 92.0).extend((apron + bottom) * 0.5),
        Vec3::new(len * 0.5, 44.0, (apron - bottom) * 0.5),
        yaw,
        WEIR,
    );
    for (end, s) in [(a, 1.0f32), (b, -1.0)] {
        let p = end + dir * s * 20.0;
        let top = t.height.sample(end.x, end.y).max(crest) + 56.0;
        push_obb_brush(
            out,
            p.extend((top + bottom) * 0.5),
            Vec3::new(36.0, 72.0, (top - bottom) * 0.5),
            yaw,
            BRIDGE_STONE,
        );
    }
}

fn push_wrecked_rail_bridge(t: &Terrain, out: &mut String, c: &Crossing) {
    let Some((w, e)) = crossing_span(t, c, FLOODPLAIN_Z - 24.0) else {
        tracing::warn!(center = ?c.center, "iron_valley rail bridge: no abutments found");
        return;
    };
    let dir = c.across;
    let side_v = dir.perp();
    let yaw = dir.y.atan2(dir.x);
    let wa = c.center - dir * w;
    let eb = c.center + dir * e;
    let bed = t.height.sample(c.center.x, c.center.y);
    const HALF_W: f32 = 88.0;
    // Stone abutments with wing walls on both banks.
    for (end, out_dir) in [(wa, -dir), (eb, dir)] {
        let g = t.height.sample(end.x, end.y);
        let top = g + 2.0;
        let bottom = RIVER_BED_Z - 48.0;
        let blk = end + out_dir * 40.0;
        push_obb_brush(
            out,
            blk.extend((top + bottom) * 0.5),
            Vec3::new(64.0, HALF_W + 40.0, (top - bottom) * 0.5),
            yaw,
            BRIDGE_STONE,
        );
        for s in [-1.0f32, 1.0] {
            let wing = blk + side_v * s * (HALF_W + 56.0);
            let wt = g + 48.0;
            push_obb_brush(
                out,
                wing.extend((wt + bottom) * 0.5),
                Vec3::new(72.0, 16.0, (wt - bottom) * 0.5),
                yaw,
                BRIDGE_STONE,
            );
        }
    }
    // Collapsed spans: each hinges on its abutment and slopes down onto the river bed
    // (climbable steel deck between riveted side girders); they meet over a broken pier stump.
    let gap = 60.0;
    for (end, toward, ground_end) in [
        (wa, dir, t.height.sample(wa.x, wa.y)),
        (eb, -dir, t.height.sample(eb.x, eb.y)),
    ] {
        let top = ground_end.max(FLOODPLAIN_Z - 24.0) + 2.0;
        let run = (c.center - end).dot(toward) - gap;
        if run < 96.0 {
            continue;
        }
        let low = (bed.max(RIVER_BED_Z) + 18.0).min(top - 40.0);
        let a3 = (end - toward * 24.0).extend(top);
        let b3 = (end + toward * run).extend(low);
        push_span(out, a3, b3, HALF_W, 16.0, STEEL);
        for s in [-1.0f32, 1.0] {
            let off = (side_v * s * (HALF_W + 6.0)).extend(0.0);
            // Side girders stand above the deck: top line raised 44 over the deck line.
            push_span(
                out,
                a3 + off + Vec3::Z * 44.0,
                b3 + off + Vec3::Z * 44.0,
                7.0,
                60.0,
                STEEL,
            );
        }
    }
    // Broken centre pier stump and a fallen girder section across it.
    let pier_top = RIVER_WATER_Z + 40.0;
    let pier_bot = RIVER_BED_Z - 48.0;
    push_obb_brush(
        out,
        c.center.extend((pier_top + pier_bot) * 0.5),
        Vec3::new(56.0, HALF_W + 24.0, (pier_top - pier_bot) * 0.5),
        yaw,
        BRIDGE_STONE,
    );
    let skew = Vec2::from_angle(0.5).rotate(side_v);
    push_span(
        out,
        (c.center - skew * 180.0).extend(RIVER_WATER_Z + 8.0),
        (c.center + skew * 160.0).extend(pier_top + 26.0),
        8.0,
        52.0,
        STEEL,
    );
}

// --- Millford bridge objective --------------------------------------------------------------

/// The Millford objective origin floats this far above the deck so bots and engineers path to a
/// point outside its solid boxes; boxes and models are shifted down to match.
const SPAN_ORIGIN_LIFT: f32 = 16.0;

fn bridge_local_boxes(b: &Bridge) -> Vec<(Vec3, Vec3)> {
    let m = objective_half_span(b);
    let hw = b.half_width;
    let drop = Vec3::Z * SPAN_ORIGIN_LIFT;
    let boxes = vec![
        (Vec3::new(-m, -hw, -DECK_THICK), Vec3::new(m, hw, 0.0)),
        (
            Vec3::new(-m, hw, -DECK_THICK),
            Vec3::new(m, hw + PARAPET_THICK, PARAPET_HEIGHT),
        ),
        (
            Vec3::new(-m, -hw - PARAPET_THICK, -DECK_THICK),
            Vec3::new(m, -hw, PARAPET_HEIGHT),
        ),
    ];
    boxes
        .into_iter()
        .map(|(lo, hi)| (lo - drop, hi - drop))
        .collect()
}

/// Walking-surface height of the `assault_footbridge` prop above its origin.
const ASSAULT_DECK_Z: f32 = 72.0;
/// Half length of the `assault_footbridge` span (local `X`).
const ASSAULT_HALF_LEN: f32 = 300.0;
/// Walking surface of assault footbridges and their causeway jetties above the water.
const ASSAULT_DECK_ABOVE_WATER: f32 = 20.0;
/// Most engineer-built assault footbridges on the map.
const MAX_ASSAULT_BRIDGES: usize = 2;

/// Engineer assault-footbridge sites: two-sided beach exits (a beach on each bank within 400
/// units along the river) whose water gap the 600-unit span covers, far from every bridge and
/// structured crossing. Returns `(river centre point, across, deck walking z, region id)`.
fn assault_bridge_sites(t: &Terrain) -> Vec<(Vec2, Vec2, f32, &'static str)> {
    let side = |c: &Crossing| (c.center.x - river_x(c.center.y)).signum();
    let beaches: Vec<&Crossing> = t
        .crossings
        .iter()
        .filter(|c| c.kind == CrossingKind::Beach)
        .collect();
    let mut cands: Vec<(f32, Vec2, Vec2, f32, &'static str)> = Vec::new();
    for (i, a) in beaches.iter().enumerate() {
        for b in &beaches[i + 1..] {
            if side(a) == side(b) || (a.center.y - b.center.y).abs() > 400.0 {
                continue;
            }
            let y = (a.center.y + b.center.y) * 0.5;
            let c = Vec2::new(river_x(y), y);
            let across = a.across.lerp(b.across, 0.5).normalize_or(Vec2::X);
            // Clear of bridges and structured crossings.
            let far_bridge = t
                .bridges
                .iter()
                .map(|br| (br.pier - c).length())
                .fold(f32::INFINITY, f32::min);
            let far_cross = t
                .crossings
                .iter()
                .filter(|x| x.kind != CrossingKind::Beach)
                .map(|x| (x.center - c).length())
                .fold(f32::INFINITY, f32::min);
            if far_bridge < 2_400.0 || far_cross < 1_600.0 {
                continue;
            }
            // Bank edges on both sides: the span bridges the middle of the channel and permanent
            // causeway jetties carry the path out from each beach to the span ends.
            let (Some(w), Some(e)) = (
                probe_bank(t, c, -across, RIVER_WATER_Z + 6.0, 800.0),
                probe_bank(t, c, across, RIVER_WATER_Z + 6.0, 800.0),
            ) else {
                continue;
            };
            if w.max(e) > 760.0 || w.min(e) < ASSAULT_HALF_LEN - 40.0 {
                continue;
            }
            let deck = RIVER_WATER_Z + ASSAULT_DECK_ABOVE_WATER;
            let Some(region) = region_at(c) else {
                continue;
            };
            cands.push((far_bridge.min(far_cross * 1.5), c, across, deck, region));
        }
    }
    // Prefer the most isolated sites, spread along the river.
    cands.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut out: Vec<(Vec2, Vec2, f32, &'static str)> = Vec::new();
    for (_, c, across, deck, region) in cands {
        if out.len() >= MAX_ASSAULT_BRIDGES {
            break;
        }
        if out.iter().all(|o| (o.0 - c).length() > 6_000.0) {
            out.push((c, across, deck, region));
        }
    }
    out
}

/// Contested (non-HQ) territory whose rectangle contains `p`.
fn region_at(p: Vec2) -> Option<&'static str> {
    super::TERRITORIES
        .iter()
        .filter(|(.., hq)| hq.is_none())
        .find(|(_, _, lo, hi, _)| p.x >= lo[0] && p.x <= hi[0] && p.y >= lo[1] && p.y <= hi[1])
        .map(|(id, ..)| *id)
}

/// Optional engineer objectives: constructible `assault_footbridge` spans (built by the owner
/// of the region, destroyable by the enemy) on alternative two-sided beach crossings.
pub(super) fn push_assault_bridges(t: &Terrain, out: &mut String) {
    for (k, (c, across, deck, region)) in assault_bridge_sites(t).into_iter().enumerate() {
        // M3b's published collision: deck slab plus both hand rails (the origin, under the
        // deck, stays outside the boxes).
        let boxes = "-300 -48 58 300 48 72;-300 42 72 300 48 110;-300 -48 72 300 -42 110";
        // `assault_footbridge_unbuilt`'s `col_*` hulls: both 70u deck stubs and the plank stack.
        let boxes_unbuilt = "-300 -48 58 -230 48 72;230 -48 58 300 48 72;-292 -36 72 -230 36 104";
        push_entity(
            out,
            &[
                ("classname", "egw_objective".to_owned()),
                ("objective_id", format!("assault_footbridge_{}", k + 1)),
                ("objective_name", "Assault Footbridge".to_owned()),
                ("origin", origin_str(c.extend(deck - ASSAULT_DECK_Z))),
                (
                    "angle",
                    format!("{:.2}", across.y.atan2(across.x).to_degrees()),
                ),
                ("kind", "constructible".to_owned()),
                ("team", "owner".to_owned()),
                ("region_id", region.to_owned()),
                ("rebuildable", "1".to_owned()),
                ("radius", "360".to_owned()),
                ("build_time_ms", "20000".to_owned()),
                ("model_built", PropKind::AssaultFootbridge.path()),
                ("model_unbuilt", PropKind::AssaultFootbridgeUnbuilt.path()),
                ("model_destroyed", String::new()),
                ("solid_boxes", boxes.to_owned()),
                ("solid_boxes_unbuilt", boxes_unbuilt.to_owned()),
                ("effect", "bridge".to_owned()),
            ],
        );
    }
}

/// Emit the `egw_objective` entity of the Millford highway span (after worldspawn).
pub(super) fn push_bridge_objective(t: &Terrain, out: &mut String) {
    let Some(b) = t.bridges.iter().find(|b| is_objective_bridge(t, b)) else {
        tracing::warn!("iron_valley: no Millford highway bridge for the bridge objective");
        return;
    };
    let dir = (b.b - b.a).normalize_or(Vec2::X);
    let mid = (b.a + b.b) * 0.5;
    let boxes = bridge_local_boxes(b)
        .iter()
        .map(|(lo, hi)| {
            format!(
                "{} {} {} {} {} {}",
                lo.x.round(),
                lo.y.round(),
                lo.z.round(),
                hi.x.round(),
                hi.y.round(),
                hi.z.round()
            )
        })
        .collect::<Vec<_>>()
        .join(";");
    push_entity(
        out,
        &[
            ("classname", "egw_objective".to_owned()),
            ("objective_id", MILLFORD_BRIDGE_ID.to_owned()),
            ("objective_name", "Millford Bridge".to_owned()),
            (
                "origin",
                origin_str(mid.extend(b.deck_top + SPAN_ORIGIN_LIFT)),
            ),
            ("angle", format!("{:.2}", dir.y.atan2(dir.x).to_degrees())),
            ("kind", "destructible".to_owned()),
            ("team", "owner".to_owned()),
            ("region_id", MILLFORD_REGION.to_owned()),
            ("rebuildable", "1".to_owned()),
            ("radius", "240".to_owned()),
            ("build_time_ms", "30000".to_owned()),
            (
                "model_built",
                format!("{MODEL_DIR}/{BRIDGE_MODEL_INTACT}.glb"),
            ),
            ("model_unbuilt", String::new()),
            (
                "model_destroyed",
                format!("{MODEL_DIR}/{BRIDGE_MODEL_DESTROYED}.glb"),
            ),
            ("solid_boxes", boxes),
            ("effect", "bridge".to_owned()),
        ],
    );
}

/// Axis-aligned box in model space into `geo`.
fn geo_box(geo: &mut GeoAccum, lo: Vec3, hi: Vec3) {
    geo.push_box(lo, hi);
}

/// Box spanning local segment `a -> b` (top centre line), pitched in the `x/z` plane.
fn geo_span(geo: &mut GeoAccum, a: Vec3, b: Vec3, half_w: f32, thick: f32, y: f32) {
    let d = b - a;
    let len = d.length();
    if len < 1.0 {
        return;
    }
    let pitch = (-d.z).atan2(Vec2::new(d.x, d.y).length());
    let axes = pitched_axes(Vec2::new(d.x, d.y), pitch);
    let center = (a + b) * 0.5 - axes[2] * (thick * 0.5) + Vec3::Y * y;
    geo.push_oriented_box(center, axes, Vec3::new(len * 0.5, half_w, thick * 0.5));
}

fn finish_bridge_glb(concrete: &GeoAccum, stone: &GeoAccum) -> Result<Vec<u8>, String> {
    let mut gb = GlbBuilder::new();
    let mat_c = gb.add_material(BRIDGE_DECK.0, [0.42, 0.41, 0.39, 1.0], 0.0, 0.9);
    let mat_s = gb.add_material(BRIDGE_STONE.0, [0.45, 0.42, 0.38, 1.0], 0.0, 0.92);
    let mc = gb.add_mesh("deck", concrete, mat_c)?;
    let ms = gb.add_mesh("masonry", stone, mat_s)?;
    let lift = Vec3::NEG_Z * SPAN_ORIGIN_LIFT;
    let n0 = gb.add_node("deck", Some(mc), lift, Vec::new());
    let n1 = gb.add_node("masonry", Some(ms), lift, Vec::new());
    gb.finish(vec![n0, n1])
}

/// Procedural intact / destroyed `.glb` models of the Millford span, sized from `t.bridges`
/// (local frame: origin at the deck-top centre, `+X` along the bridge).
pub(super) fn bridge_objective_glbs(t: &Terrain) -> Result<Vec<(String, Vec<u8>)>, String> {
    let Some(b) = t.bridges.iter().find(|b| is_objective_bridge(t, b)) else {
        return Ok(Vec::new());
    };
    let m = objective_half_span(b);
    let hw = b.half_width;
    let uv = Vec2::splat(128.0);
    // Intact: deck slab, parapets with capstones, kerbs.
    let mut conc = GeoAccum::with_uv_scale(uv);
    let mut stone = GeoAccum::with_uv_scale(uv);
    geo_box(
        &mut conc,
        Vec3::new(-m, -hw, -DECK_THICK),
        Vec3::new(m, hw, 0.0),
    );
    for s in [-1.0f32, 1.0] {
        let (y0, y1) = if s > 0.0 {
            (hw, hw + PARAPET_THICK)
        } else {
            (-hw - PARAPET_THICK, -hw)
        };
        geo_box(
            &mut stone,
            Vec3::new(-m, y0, -DECK_THICK),
            Vec3::new(m, y1, PARAPET_HEIGHT - 6.0),
        );
        geo_box(
            &mut stone,
            Vec3::new(-m, y0 - 3.0, PARAPET_HEIGHT - 6.0),
            Vec3::new(m, y1 + 3.0, PARAPET_HEIGHT),
        );
        let (k0, k1) = if s > 0.0 {
            (hw - 20.0, hw)
        } else {
            (-hw, -hw + 20.0)
        };
        geo_box(&mut conc, Vec3::new(-m, k0, 0.0), Vec3::new(m, k1, 6.0));
    }
    let intact = finish_bridge_glb(&conc, &stone)?;

    // Destroyed: ragged ends drooping from both stubs, the middle slabs collapsed onto the bed
    // around the pier, parapet blocks and rubble in the water.
    let bed = t
        .height
        .sample(river_crossing_point(b).x, river_crossing_point(b).y)
        .min(RIVER_WATER_Z - 40.0)
        - b.deck_top;
    let water = RIVER_WATER_Z - b.deck_top;
    let mut conc = GeoAccum::with_uv_scale(uv);
    let mut stone = GeoAccum::with_uv_scale(uv);
    let droop = (m * 0.42).min(280.0);
    let dir = (b.b - b.a).normalize_or(Vec2::X);
    let px = (river_crossing_point(b) - (b.a + b.b) * 0.5).dot(dir);
    for s in [-1.0f32, 1.0] {
        // Hanging end: hinged at the stub (x = s*m), dropping ~26 degrees toward the centre.
        let a = Vec3::new(s * m, 0.0, 0.0);
        let b3 = Vec3::new(s * (m - droop * 0.9), 0.0, -droop * 0.45);
        for (y, half) in [(-hw * 0.5, hw * 0.5), (hw * 0.55, hw * 0.45)] {
            let shorten = if y > 0.0 { 0.75 } else { 1.0 };
            geo_span(&mut conc, a, a + (b3 - a) * shorten, half, DECK_THICK, y);
        }
        // Parapet stub on the hanging end.
        for py in [hw + PARAPET_THICK * 0.5, -hw - PARAPET_THICK * 0.5] {
            let f = if py > 0.0 { 0.55 } else { 0.85 };
            geo_span(
                &mut stone,
                a + Vec3::Z * PARAPET_HEIGHT,
                a + (b3 - a) * f + Vec3::Z * PARAPET_HEIGHT,
                PARAPET_THICK * 0.5,
                PARAPET_HEIGHT + DECK_THICK,
                py,
            );
        }
        // Collapsed slab: from below the broken end down onto the river bed near the pier.
        let top = Vec3::new(s * (m - droop * 0.9 - 20.0), 0.0, water + 46.0);
        let low = Vec3::new(px + s * 90.0, 0.0, bed + 30.0);
        geo_span(&mut conc, top, low, hw * 0.8, DECK_THICK, s * hw * 0.15);
        // Toppled parapet blocks and rubble at the waterline.
        for k in 0..3 {
            let x = s * (m * (0.25 + 0.18 * k as f32));
            let y = (if k % 2 == 0 { 1.0 } else { -1.0 }) * (hw * 0.6);
            let z = water - 10.0 + 6.0 * k as f32;
            let tilt = 0.25 + 0.2 * k as f32;
            geo_span(
                &mut stone,
                Vec3::new(x - 70.0, 0.0, z + 26.0 * tilt),
                Vec3::new(x + 70.0, 0.0, z - 26.0 * tilt),
                PARAPET_THICK * 0.6,
                PARAPET_HEIGHT * 0.8,
                y,
            );
        }
    }
    // Rubble heap around the pier head.
    for k in 0..6 {
        let a = k as f32 * 1.05;
        let c = Vec3::new(
            px + a.cos() * 70.0,
            a.sin() * hw * 0.5,
            water + 4.0 + (k % 3) as f32 * 10.0,
        );
        geo_box(
            &mut stone,
            c - Vec3::new(26.0, 22.0, 18.0),
            c + Vec3::new(26.0, 22.0, 14.0),
        );
    }
    let destroyed = finish_bridge_glb(&conc, &stone)?;
    Ok(vec![
        (format!("{MODEL_DIR}/{BRIDGE_MODEL_INTACT}.glb"), intact),
        (
            format!("{MODEL_DIR}/{BRIDGE_MODEL_DESTROYED}.glb"),
            destroyed,
        ),
    ])
}

// --- Deck cover --------------------------------------------------------------------------------

fn stock_at(m: StockModel, p: Vec2, z: f32, yaw_deg: f32) -> EgwInstance {
    EgwInstance {
        model_path: m.path.to_owned(),
        origin: [
            (p.x * 10.0).round() / 10.0,
            (p.y * 10.0).round() / 10.0,
            ((z + m.ground_offset) * 10.0).round() / 10.0,
        ],
        angles_deg: [0.0, (yaw_deg.rem_euclid(360.0) * 10.0).round() / 10.0, 0.0],
        scale: 1.0,
        hlod_cluster: None,
        gameplay_occluder: false,
        portal_area: -1,
        lod_models: Vec::new(),
    }
}

/// Cover on the road bridge decks: a sandbag nest, a wrecked lorry against a parapet and a
/// staggered row of dragon's teeth, arranged as a chicane that always leaves a `>= 200`-unit
/// vehicle lane. On the destructible Millford span the cover stands on the permanent stubs.
pub(super) fn bridge_cover_instances(t: &Terrain) -> Vec<EgwInstance> {
    let mut out = Vec::new();
    for (bi, b) in t.bridges.iter().enumerate() {
        let dir = (b.b - b.a).normalize_or(Vec2::X);
        let across = dir.perp();
        let yaw = dir.y.atan2(dir.x).to_degrees();
        let len = (b.b - b.a).length();
        let mid = (b.a + b.b) * 0.5;
        let hw = b.half_width;
        let flip = if bi.is_multiple_of(2) { 1.0f32 } else { -1.0 };
        let (x_teeth, x_lorry, x_bags) = if is_objective_bridge(t, b) {
            let m = objective_half_span(b);
            let stub = len * 0.5 - m;
            (-(m + stub * 0.5), f32::NAN, m + stub * 0.5)
        } else {
            (-len * 0.3, len * 0.02, len * 0.3)
        };
        // Dragon's teeth: two blocks on one side (lane on the other).
        for k in 0..2 {
            let p = mid + dir * x_teeth + across * flip * (hw - 50.0 - k as f32 * 92.0);
            out.push(stock_at(
                stock::DRAGON_TEETH,
                p,
                b.deck_top,
                yaw + 90.0 + k as f32 * 15.0,
            ));
        }
        // Wrecked lorry nosed into the opposite parapet.
        if x_lorry.is_finite() {
            let p = mid + dir * x_lorry - across * flip * (hw - 68.0);
            let lorry_yaw = yaw + if flip > 0.0 { 188.0 } else { 172.0 };
            // The stock body's origin sits at its rear axle: shift back by half its length.
            let back = Vec2::from_angle(lorry_yaw.to_radians()) * 138.0;
            out.push(stock_at(
                stock::TRUCK_WRECK,
                p - back,
                b.deck_top,
                lorry_yaw,
            ));
        }
        // Sandbag nest (L-shaped) against the teeth side.
        let p = mid + dir * x_bags + across * flip * (hw - 40.0);
        out.push(stock_at(stock::SANDBAGS, p, b.deck_top, yaw));
        out.push(stock_at(
            stock::SANDBAGS,
            p - across * flip * 70.0 - dir * 50.0,
            b.deck_top,
            yaw + 90.0,
        ));
    }
    out
}

// --- Fords / beaches: stepping stones and gravel ------------------------------------------------

/// Stepping-stone / gravel dressing props at fords and beaches: `(kind, pos, yaw, scale)`.
pub(super) fn crossing_dressing(t: &Terrain) -> Vec<(PropKind, Vec3, f32, f32)> {
    let mut out = Vec::new();
    for (ci, c) in t.crossings.iter().enumerate() {
        let side_v = c.across.perp();
        match c.kind {
            CrossingKind::Ford => {
                // A staggered line of flat stepping stones just breaking the surface.
                let Some((w, e)) = crossing_span(t, c, RIVER_WATER_Z + 4.0) else {
                    continue;
                };
                let mut u = -w + 40.0;
                let mut k = 0u32;
                while u < e - 40.0 {
                    let h = crate::noise::hash_u32(ci as u32 * 977 + k);
                    let jitter = ((h & 0xff) as f32 / 255.0 - 0.5) * 70.0;
                    let p = c.center + c.across * u + side_v * (c.half_width * 0.25 + jitter);
                    let s = 0.3 + ((h >> 8) & 0xff) as f32 / 255.0 * 0.08;
                    let z = RIVER_WATER_Z + 5.0 - 84.0 * s;
                    out.push((PropKind::RockSlab, p.extend(z), ((h >> 16) % 360) as f32, s));
                    u += 96.0 + ((h >> 24) & 0x3f) as f32;
                    k += 1;
                }
            }
            CrossingKind::Beach | CrossingKind::Weir | CrossingKind::WreckedRailBridge => {
                // Gravel / cobble scatter on both exits.
                for k in 0..8u32 {
                    let h = crate::noise::hash_u32(ci as u32 * 7919 + k * 31 + 5);
                    let s_side = if k.is_multiple_of(2) { -1.0 } else { 1.0 };
                    let along = (((h & 0xff) as f32 / 255.0) - 0.5) * 2.0 * c.half_width;
                    let Some(edge) =
                        probe_bank(t, c.center, c.across * s_side, RIVER_WATER_Z, 1_200.0)
                    else {
                        continue;
                    };
                    let p = c.center
                        + c.across * s_side * (edge + 30.0 + ((h >> 8) & 0x7f) as f32)
                        + side_v * along;
                    let s = 0.22 + ((h >> 16) & 0xff) as f32 / 255.0 * 0.14;
                    let z = t.height.sample(p.x, p.y) - 30.0 * s;
                    out.push((
                        PropKind::RockBoulder,
                        p.extend(z),
                        ((h >> 4) % 360) as f32,
                        s,
                    ));
                }
            }
            CrossingKind::Footbridge => {}
        }
    }
    out
}
