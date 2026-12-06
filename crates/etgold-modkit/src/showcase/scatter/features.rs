use glam::Vec2;

use super::super::fieldcraft::{FeatureKind, HEDGE_LEN};
use super::super::props::PropKind;
use super::super::river;
use super::{Ctx, Scattered, push_tree, rock_kind, unit};
use crate::noise::hash_u32;

/// Authored hedgerow props `(full, gate gap)` (`None`: rows of `bush_round` stand in).
const HEDGEROW: Option<(PropKind, PropKind)> = Some((PropKind::Hedgerow, PropKind::HedgerowGap));

/// Generic prop at `p` (yaw in degrees), grounded at the lowest sample under radius `r`.
#[allow(clippy::too_many_arguments)]
fn prop_at(
    ctx: &Ctx<'_>,
    kind: PropKind,
    p: Vec2,
    yaw_deg: f32,
    scale: f32,
    r: f32,
    sink: f32,
    h: u32,
) -> Scattered {
    let z = ctx.ground(p, r) - sink;
    Scattered {
        kind,
        pos: p.extend(z),
        angles: [0.0, yaw_deg.round(), 0.0],
        scale: (scale * 100.0).round() / 100.0,
        priority: h,
    }
}

/// Materialise the fieldcraft plan: hedgerows, belt / standard trees, wood-edge skirts, copses
/// and room / roadside cover features.
pub(super) fn push_fieldcraft(ctx: &Ctx<'_>, out: &mut Vec<Scattered>) {
    let t = ctx.t;
    let plan = ctx.plan;
    let yaw_of = |d: Vec2| d.y.atan2(d.x).to_degrees();
    // Hedgerows.
    for hp in &plan.hedges {
        let ends = [
            hp.c - hp.dir * (HEDGE_LEN * 0.5),
            hp.c + hp.dir * (HEDGE_LEN * 0.5),
        ];
        if !ctx.keep_ok(hp.c, 80.0) || ends.iter().any(|e| !ctx.keep_ok(*e, 60.0)) {
            continue;
        }
        if let Some((full, gate)) = HEDGEROW {
            let hf = t.height.sample(ends[1].x, ends[1].y);
            let hb = t.height.sample(ends[0].x, ends[0].y);
            let pitch = -(hf - hb).atan2(HEDGE_LEN).to_degrees();
            let mid_line = (hf + hb) * 0.5;
            let mut dz = 0.0f32;
            for f in [-0.5f32, -0.25, 0.0, 0.25, 0.5] {
                let q = hp.c + hp.dir * (HEDGE_LEN * f);
                let line = mid_line + (hf - hb) * f;
                dz = dz.min(t.height.sample(q.x, q.y) - line);
            }
            let flip = if hp.hash & 1 == 0 { 0.0 } else { 180.0 };
            out.push(Scattered {
                kind: if hp.gate { gate } else { full },
                pos: hp.c.extend(mid_line + dz - 8.0),
                angles: [
                    if flip == 0.0 { pitch } else { -pitch }.round(),
                    (yaw_of(hp.dir) + flip).round(),
                    0.0,
                ],
                scale: 1.0,
                priority: hp.hash,
            });
        } else {
            // Stand-in: a dense row of round bushes with low filler.
            for k in 0..3u32 {
                let hk = hash_u32(hp.hash ^ k.wrapping_mul(0x3c6e_f372));
                if hp.gate && k == 1 {
                    continue;
                }
                let along = (k as f32 - 1.0) * (HEDGE_LEN / 3.0) + (unit(hk) - 0.5) * 24.0;
                let q = hp.c + hp.dir * along + hp.dir.perp() * ((unit(hk ^ 1) - 0.5) * 30.0);
                let s = 1.45 + 0.3 * unit(hk ^ 2);
                out.push(prop_at(
                    ctx,
                    PropKind::BushRound,
                    q,
                    unit(hk ^ 3) * 360.0,
                    s,
                    50.0 * s,
                    8.0 * s,
                    hk,
                ));
            }
        }
    }
    // Belt trees and hedgerow standards.
    for &(p, h) in &plan.belt_trees {
        push_tree(ctx, out, p, h);
    }
    for &(p, h) in &plan.skirt_bushes {
        if ctx.clear(p, 40.0, 40.0, 0.82) {
            let s = 0.9 + 0.5 * unit(hash_u32(h ^ 0x6060));
            let kind = if h.is_multiple_of(4) {
                PropKind::BushLow
            } else {
                PropKind::BushRound
            };
            out.push(prop_at(
                ctx,
                kind,
                p,
                unit(h ^ 9) * 360.0,
                s,
                50.0 * s,
                6.0 * s,
                h,
            ));
        }
    }
    // Stepping stones at fords and cobbles at bank exits (positions from `river.rs`).
    for (k, (kind, pos, yaw, scale)) in river::crossing_dressing(t).into_iter().enumerate() {
        if ctx.keep_ok(Vec2::new(pos.x, pos.y), 40.0) {
            out.push(Scattered {
                kind,
                pos,
                angles: [0.0, yaw.round(), 0.0],
                scale: (scale * 100.0).round() / 100.0,
                priority: hash_u32(k as u32 ^ 0x5701),
            });
        }
    }
    // Room and roadside cover features.
    for f in &plan.features {
        let h = f.hash;
        let along = f.dir;
        let across = along.perp();
        match f.kind {
            FeatureKind::Copse => {
                let n = 3 + (h % 3);
                let rad = 200.0 + unit(h ^ 0x10) * 160.0;
                for k in 0..n {
                    let hk = hash_u32(h ^ (k + 1).wrapping_mul(0x9e37_79b9));
                    let a = unit(hk) * std::f32::consts::TAU;
                    let d = rad * unit(hk ^ 0x2).sqrt();
                    push_tree(ctx, out, f.p + Vec2::new(a.cos(), a.sin()) * d, hk);
                }
                for k in 0..3u32 {
                    let hk = hash_u32(h ^ (k + 31).wrapping_mul(0x85eb_ca6b));
                    let a = unit(hk) * std::f32::consts::TAU;
                    let q = f.p + Vec2::new(a.cos(), a.sin()) * (rad + 70.0 + unit(hk ^ 4) * 60.0);
                    if ctx.clear(q, 40.0, 40.0, 0.82) {
                        let s = 0.9 + 0.5 * unit(hk ^ 5);
                        out.push(prop_at(
                            ctx,
                            PropKind::BushRound,
                            q,
                            unit(hk ^ 6) * 360.0,
                            s,
                            50.0 * s,
                            6.0 * s,
                            hk,
                        ));
                    }
                }
            }
            FeatureKind::Haystacks => {
                let n = 2;
                for k in 0..n {
                    let hk = hash_u32(h ^ (k as u32 + 3).wrapping_mul(0x27d4_eb2d));
                    let q = f.p
                        + along * ((k as f32 - (n - 1) as f32 * 0.5) * 250.0)
                        + across * ((unit(hk) - 0.5) * 80.0);
                    if ctx.clear(q, 80.0, 120.0, 0.9) {
                        out.push(prop_at(
                            ctx,
                            PropKind::Haystack,
                            q,
                            unit(hk ^ 1) * 360.0,
                            1.0,
                            70.0,
                            6.0,
                            hk,
                        ));
                    }
                }
            }
            FeatureKind::RuinedWall => {
                let n = 1 + i32::from(h.is_multiple_of(5));
                for k in 0..n {
                    let hk = hash_u32(h ^ (k as u32 + 9).wrapping_mul(0x1656_67b1));
                    let skew = (unit(hk) - 0.5) * 0.5;
                    let d = (along * skew.cos() + across * skew.sin()).normalize_or_zero();
                    let q = f.p + along * (k as f32 * 250.0);
                    if ctx.clear(q, 50.0, 80.0, 0.88)
                        && ctx.clear(q + d * 100.0, 20.0, 60.0, 0.8)
                        && ctx.clear(q - d * 100.0, 20.0, 60.0, 0.8)
                    {
                        out.push(prop_at(
                            ctx,
                            PropKind::StoneWallRuined,
                            q,
                            yaw_of(d),
                            1.0,
                            110.0,
                            4.0,
                            hk,
                        ));
                    }
                }
            }
            FeatureKind::LogPile => {
                if ctx.clear(f.p, 60.0, 80.0, 0.9) {
                    out.push(prop_at(
                        ctx,
                        PropKind::TimberLogPile,
                        f.p,
                        yaw_of(along),
                        1.0,
                        70.0,
                        3.0,
                        h,
                    ));
                }
                let q = f.p + across * 150.0 + along * 60.0;
                if ctx.clear(q, 60.0, 80.0, 0.85) {
                    let yaw = yaw_of(along) + (unit(h ^ 7) - 0.5) * 70.0;
                    out.push(prop_at(
                        ctx,
                        PropKind::FallenLog,
                        q,
                        yaw,
                        1.0,
                        56.0,
                        3.0,
                        h ^ 7,
                    ));
                }
            }
            FeatureKind::FieldTree => {
                let q = f.p;
                let s = 1.1 + 0.25 * unit(h ^ 0x44);
                if ctx.clear(q, 60.0, 60.0, 0.85) {
                    out.push(prop_at(
                        ctx,
                        PropKind::TreeLarge,
                        q,
                        (h % 4) as f32 * 90.0,
                        s,
                        24.0 * s,
                        6.0,
                        h,
                    ));
                }
                for k in 0..3u32 {
                    let hk = hash_u32(h ^ (k + 50));
                    let a = unit(hk) * std::f32::consts::TAU;
                    let b = q + Vec2::new(a.cos(), a.sin()) * (190.0 + unit(hk ^ 1) * 60.0);
                    if ctx.clear(b, 40.0, 40.0, 0.82) {
                        out.push(prop_at(
                            ctx,
                            PropKind::BushRound,
                            b,
                            unit(hk ^ 2) * 360.0,
                            1.0,
                            50.0,
                            6.0,
                            hk,
                        ));
                    }
                }
            }
            FeatureKind::Boulders => {
                let n = 2 + (h % 2);
                for k in 0..n {
                    let hk = hash_u32(h ^ (k + 70).wrapping_mul(0x7feb_352d));
                    let a = unit(hk) * std::f32::consts::TAU;
                    let q = f.p
                        + Vec2::new(a.cos(), a.sin())
                            * (if k == 0 {
                                0.0
                            } else {
                                120.0 + unit(hk ^ 1) * 90.0
                            });
                    let kind = rock_kind(q, hk);
                    let s = if k == 0 { 1.15 } else { 0.7 } + 0.25 * unit(hk ^ 2);
                    let r = kind.half_footprint().length() * s;
                    if ctx.clear(q, r * 0.8, 80.0, 0.84) {
                        out.push(prop_at(
                            ctx,
                            kind,
                            q,
                            unit(hk ^ 3) * 360.0,
                            s,
                            r * 0.6,
                            10.0 * s,
                            hk,
                        ));
                    }
                }
            }
            FeatureKind::BushClump => {
                for k in 0..4u32 {
                    let hk = hash_u32(h ^ (k + 90).wrapping_mul(0x2545_f491));
                    let q = f.p
                        + along * ((k as f32 - 1.5) * 85.0)
                        + across * ((unit(hk) - 0.5) * 50.0);
                    if ctx.clear(q, 40.0, 60.0, 0.82) {
                        let s = 1.0 + 0.4 * unit(hk ^ 1);
                        out.push(prop_at(
                            ctx,
                            PropKind::BushRound,
                            q,
                            unit(hk ^ 2) * 360.0,
                            s,
                            50.0 * s,
                            6.0 * s,
                            hk,
                        ));
                    }
                }
            }
        }
    }
}
