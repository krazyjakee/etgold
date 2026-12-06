//! Iron Valley river structures: road bridges (with the destructible Millford span), permanent
//! footbridges, the walkable weir crest, the wrecked rail bridge, stone towpath ledges under the
//! road bridges, cover on the bridge decks and optional engineer-built assault footbridges.
//!
//! Everything is derived from the terrain API (`t.bridges`, `t.crossings`, heights) so it
//! follows any reshaping of the river: spans are found by probing the terrain across the
//! channel, never from fixed coordinates.

mod objective_span;

use std::fmt::Write as _;

use glam::{Vec2, Vec3};

use self::objective_span::{ASSAULT_HALF_LEN, assault_bridge_sites};
pub(super) use self::objective_span::{
    bridge_cover_instances, bridge_objective_glbs, crossing_dressing, push_assault_bridges,
    push_bridge_objective,
};
use super::terrain::{
    Bridge, Crossing, CrossingKind, FLOODPLAIN_Z, RIVER_BED_Z, RIVER_WATER_Z, Terrain, river_x,
};
use super::{BRIDGE_DECK, BRIDGE_STONE, fmt_axis, fmt_f, push_obb_brush};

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
        tracing::warn!(center = ?c.center, "ironvalley footbridge: no landings found");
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
        tracing::warn!(center = ?c.center, "ironvalley weir: no banks found");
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
        tracing::warn!(center = ?c.center, "ironvalley rail bridge: no abutments found");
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
