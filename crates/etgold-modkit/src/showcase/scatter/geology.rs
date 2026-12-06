use glam::Vec2;

use super::super::IRON_VALLEY_HALF_EXTENT as HALF;
use super::super::props::PropKind;
use super::super::terrain::{RIVER_END_Y, RIVER_WATER_Z, river_beach_weight, river_x};
use super::{
    Ctx, MAX_REEDS, MAX_RIVER_ROCKS, MAX_ROCKS, Scattered, forest_mask, jittered, rock_kind, thin,
    unit,
};
use crate::noise::{fbm, hash_u32, smoothstep};

/// Scatter slope/ridge boulders, satellite cover pockets, riverbank rocks, and dense gorge
/// rockfall + conifers sealing both ends of the river.
///
/// Returns `(rocks, pocket_centers, gorge_trees)`.
pub(super) fn scatter_rocks_and_gorge(
    ctx: &Ctx<'_>,
) -> (Vec<Scattered>, Vec<(Vec2, f32)>, Vec<Scattered>) {
    let t = ctx.t;
    let mut rocks = Vec::new();
    let mut pocket_centers: Vec<(Vec2, f32)> = Vec::new();
    let push_rock =
        |out: &mut Vec<Scattered>, p: Vec2, h: u32, scale: f32, prio_salt: u32| -> Option<f32> {
            let kind = rock_kind(p, h);
            let half = kind.half_footprint() * scale;
            let r = half.length();
            // Keep rocks off sheer cliffs (nz < 0.72) so boulders never overhang vertical slopes.
            if !ctx.clear(p, r * 0.85, 80.0, 0.72) {
                return None;
            }
            let yaw_deg = (unit(hash_u32(h ^ 0x5151)) * 360.0).round();
            let yaw = yaw_deg.to_radians();
            let fwd = Vec2::new(yaw.cos(), yaw.sin());
            let left = fwd.perp();
            let h_f = t.height.sample((p + fwd * half.x).x, (p + fwd * half.x).y);
            let h_b = t.height.sample((p - fwd * half.x).x, (p - fwd * half.x).y);
            let h_l = t
                .height
                .sample((p + left * half.y).x, (p + left * half.y).y);
            let h_r = t
                .height
                .sample((p - left * half.y).x, (p - left * half.y).y);
            let u = unit(hash_u32(h ^ 0x9999));
            let v = unit(hash_u32(h ^ 0x3131));
            let pitch_deg = (-(h_f - h_b).atan2(2.0 * half.x).to_degrees() * 0.75
                + (u - 0.5) * 8.0)
                .clamp(-24.0, 24.0)
                .round();
            let roll_deg = ((h_l - h_r).atan2(2.0 * half.y).to_degrees() * 0.75 + (v - 0.5) * 8.0)
                .clamp(-24.0, 24.0)
                .round();
            let (sp, cp) = pitch_deg.to_radians().sin_cos();
            let (sr, cr) = roll_deg.to_radians().sin_cos();
            let mut req_z = t.height.sample(p.x, p.y);
            for &sx in &[-1.0f32, 0.0, 1.0] {
                for &sy in &[-1.0f32, 0.0, 1.0] {
                    let lx = sx * half.x;
                    let ly = sy * half.y;
                    let q = p + fwd * lx + left * ly;
                    let gh = t.height.sample(q.x, q.y);
                    let base_dz = -lx * sp + ly * sr * cp - 8.0 * scale * cr * cp;
                    req_z = req_z.min(gh - base_dz);
                }
            }
            let z = req_z - 4.0 * scale;
            out.push(Scattered {
                kind,
                pos: p.extend(z),
                angles: [pitch_deg, yaw_deg, roll_deg],
                scale: (scale * 100.0).round() / 100.0,
                priority: hash_u32(h ^ prio_salt),
            });
            Some(r)
        };

    for (p, h) in jittered(500.0, 201) {
        let z = t.height.sample(p.x, p.y);
        let nz = t.height.normal(p.x, p.y).z;
        let cluster = smoothstep(0.18, 0.45, fbm(p.x / 3_000.0, p.y / 3_000.0, 3, 0.5, 35));
        let open_hill =
            smoothstep(280.0, 620.0, z) * (1.0 - smoothstep(0.1, 0.4, forest_mask(p.x, p.y)));
        let prob = 0.04
            + 0.52 * smoothstep(0.97, 0.80, nz)
            + 0.35 * smoothstep(800.0, 1_700.0, z)
            + 0.30 * cluster
            + 0.16 * open_hill;
        if unit(h) >= prob {
            continue;
        }
        let scale = (0.65 + unit(hash_u32(h ^ 0x4444)).powf(1.6)).min(1.45);
        let Some(r) = push_rock(&mut rocks, p, h, scale, 0x2468) else {
            continue;
        };

        // Satellite boulders around prominent rocks to form squad-sized cover pockets.
        if scale >= 0.85 {
            pocket_centers.push((p, r));
            let sats = 1 + (hash_u32(h ^ 0x1122) % 3) as usize;
            for k in 0..sats {
                let hk = hash_u32(h ^ (k as u32 + 1).wrapping_mul(0x9e37_79b9));
                let ang = unit(hk) * std::f32::consts::TAU;
                let dist = r + 75.0 + unit(hk ^ 0xaa) * 140.0;
                let q = p + Vec2::new(ang.cos(), ang.sin()) * dist;
                let s_scale = (0.45 + unit(hk ^ 0xbb) * 0.45) * scale;
                push_rock(&mut rocks, q, hk, s_scale, 0x3579);
            }
        }
    }
    thin(&mut rocks, MAX_ROCKS);

    // Riverbank boulders, mossy rocks framing beach coves, and dense gorge rockfall + conifers
    // sealing both north and south ends of the river behind the barbed-wire barriers.
    let mut river_rocks = Vec::new();
    let push_river_rock =
        |out: &mut Vec<Scattered>, mut p: Vec2, h: u32, scale: f32, force_gorge: bool| {
            let kind = match hash_u32(h ^ 0x7171) % 3 {
                0 => PropKind::RockMossy,
                1 => PropKind::RockBoulder,
                _ => PropKind::RockSlab,
            };
            let half = kind.half_footprint() * scale;
            let r = half.length();
            if force_gorge {
                // Keep gorge rockfall hulls strictly behind the river-end `common/clip` barrier.
                let sign = p.y.signum();
                let y_bar = sign * RIVER_END_Y;
                let dx_dy = (river_x(y_bar + 128.0) - river_x(y_bar - 128.0)) / 256.0;
                let out_dir = Vec2::new(sign * dx_dy, sign).normalize();
                let bar_base = Vec2::new(river_x(y_bar), y_bar);
                let min_along = 120.0 + r;
                let along = (p - bar_base).dot(out_dir);
                if along < min_along {
                    p += out_dir * (min_along - along);
                }
                if p.x.abs() > HALF - 400.0 || p.y.abs() > HALF - 400.0 {
                    return;
                }
            } else if !ctx.clear_river_rock(p, r * 0.75) {
                return;
            }
            let yaw_deg = (unit(hash_u32(h ^ 0x5151)) * 360.0).round();
            let pitch_deg = ((unit(hash_u32(h ^ 0x9999)) - 0.5) * 14.0).round();
            let roll_deg = ((unit(hash_u32(h ^ 0x3131)) - 0.5) * 14.0).round();
            // Sink into the lowest bank sample under the whole footprint (no overhangs).
            let z = ctx.ground(p, r * 0.95) - 18.0 * scale;
            out.push(Scattered {
                kind,
                pos: p.extend(z),
                angles: [pitch_deg, yaw_deg, roll_deg],
                scale: (scale * 100.0).round() / 100.0,
                priority: hash_u32(h ^ 0x4242),
            });
        };

    let mut y_rk = -RIVER_END_Y + 350.0;
    let mut rk_idx = 0u32;
    while y_rk <= RIVER_END_Y - 350.0 {
        let rx = river_x(y_rk);
        for side in [-1.0_f32, 1.0] {
            let h =
                hash_u32(rk_idx.wrapping_mul(0x9e37_79b9) ^ if side > 0.0 { 0x301 } else { 0x602 });
            // Probe outward from the river channel to find the water's edge and lower bank.
            let mut shore_off = None;
            for step in 0..16 {
                let probe = 190.0 + step as f32 * 28.0;
                let pz = t.height.sample(rx + side * probe, y_rk);
                if (RIVER_WATER_Z - 14.0..=RIVER_WATER_Z + 85.0).contains(&pz) {
                    shore_off = Some(probe);
                    break;
                }
            }
            let Some(off) = shore_off else {
                continue;
            };
            let base_p = Vec2::new(
                rx + side * (off + (unit(h ^ 0x19) - 0.35) * 90.0),
                y_rk + (unit(h ^ 0x2a) - 0.5) * 120.0,
            );
            let bw = river_beach_weight(base_p.x, base_p.y);
            // Favour rocky outcrops framing beach flanks (`0.05..=0.42`) and varied shoreline banks.
            let prob = if (0.05..=0.42).contains(&bw) {
                0.78
            } else {
                0.48
            };
            if unit(h) < prob {
                let scale = 0.55 + 0.72 * unit(hash_u32(h ^ 0x3b));
                push_river_rock(&mut river_rocks, base_p, h, scale, false);
                if unit(hash_u32(h ^ 0x4c)) < 0.45 {
                    let h2 = hash_u32(h ^ 0x5d5d);
                    let ang = unit(h2) * std::f32::consts::TAU;
                    let sat =
                        base_p + Vec2::new(ang.cos(), ang.sin()) * (65.0 + 65.0 * unit(h2 ^ 7));
                    let s_scale = (0.45 + 0.35 * unit(h2 ^ 13)) * scale;
                    push_river_rock(&mut river_rocks, sat, h2, s_scale, false);
                }
            }
        }
        y_rk += 220.0;
        rk_idx += 1;
    }
    thin(&mut river_rocks, MAX_RIVER_ROCKS);

    // Massive gorge boulders & dense conifers sealing both north and south river ends behind the
    // barbed-wire barriers so sightlines never reach the map border.
    let mut gorge_rocks = Vec::new();
    let mut gorge_trees = Vec::new();
    for (ei, sign) in [-1.0_f32, 1.0].into_iter().enumerate() {
        for row in 0..7u32 {
            let y = sign * (RIVER_END_Y + 260.0 + row as f32 * 310.0);
            let rx = river_x(y);
            for col in -5..=5i32 {
                let h = hash_u32(
                    ((ei as u32) * 1_009) ^ (row * 97) ^ (((col + 16) as u32) * 31) ^ 0x6046_e001,
                );
                let x = rx + col as f32 * 220.0 + (unit(h) - 0.5) * 110.0;
                let p = Vec2::new(x, y + (unit(h ^ 0x17) - 0.5) * 120.0);
                if p.x.abs() > HALF - 400.0 || p.y.abs() > HALF - 400.0 {
                    continue;
                }
                let scale = 1.65 + 1.65 * unit(hash_u32(h ^ 0x28));
                push_river_rock(&mut gorge_rocks, p, h, scale, true);
            }
        }
        for row in 0..8u32 {
            let y = sign * (RIVER_END_Y + 350.0 + row as f32 * 360.0);
            let rx = river_x(y);
            for col in -6..=6i32 {
                let h = hash_u32(
                    ((ei as u32) * 2_017) ^ (row * 131) ^ (((col + 20) as u32) * 43) ^ 0x71ee_6046,
                );
                let x = rx + col as f32 * 340.0 + (unit(h) - 0.5) * 150.0;
                let p = Vec2::new(x, y + (unit(h ^ 0x39) - 0.5) * 150.0);
                if p.x.abs() > HALF - 450.0 || p.y.abs() > HALF - 450.0 {
                    continue;
                }
                let z = t.height.sample(p.x, p.y);
                if !(RIVER_WATER_Z + 95.0..=2_300.0).contains(&z) || unit(h ^ 0x55) > 0.72 {
                    continue;
                }
                let kind = if h & 1 == 0 {
                    PropKind::TreeTall
                } else {
                    PropKind::TreeWide
                };
                let scale = 0.95 + 0.55 * unit(hash_u32(h ^ 0x66));
                let gz = ctx.ground(p, 24.0 * scale) - 8.0;
                gorge_trees.push(Scattered {
                    kind,
                    pos: p.extend(gz),
                    angles: [0.0, (h % 4) as f32 * 90.0, 0.0],
                    scale: (scale * 100.0).round() / 100.0,
                    priority: hash_u32(h ^ 0x77),
                });
            }
        }
    }
    rocks.extend(river_rocks);
    rocks.extend(gorge_rocks);
    (rocks, pocket_centers, gorge_trees)
}

/// Riverbank cattails & sedge reeds along the meandering shoreline shelves and banks (kept
/// inside the playable river and framing rather than blocking the pebble beaches).
pub(super) fn scatter_reeds(ctx: &Ctx<'_>) -> Vec<Scattered> {
    let t = ctx.t;
    let mut reeds = Vec::new();
    let mut y_r = -RIVER_END_Y + 200.0;
    let mut r_idx = 0u32;
    while y_r <= RIVER_END_Y - 200.0 {
        let rx = river_x(y_r);
        for side in [-1.0_f32, 1.0] {
            let h =
                hash_u32(r_idx.wrapping_mul(0x9e37_79b9) ^ if side > 0.0 { 0x11 } else { 0x22 });
            if unit(h) < 0.78 {
                let mut found_bank = None;
                for step in 0..16 {
                    let probe_off = 185.0 + step as f32 * 26.0;
                    let pz = t.height.sample(rx + side * probe_off, y_r);
                    if (RIVER_WATER_Z - 2.0..=RIVER_WATER_Z + 48.0).contains(&pz) {
                        found_bank = Some(probe_off + 10.0 * unit(h ^ 0x33));
                        break;
                    }
                }
                let bank_off = found_bank.unwrap_or_else(|| 250.0 + unit(h ^ 0x33) * 140.0);
                let base_p = Vec2::new(rx + side * bank_off, y_r + (unit(h ^ 0x44) - 0.5) * 80.0);
                let clump_n = 3 + (h % 3) as usize;
                for k in 0..clump_n {
                    let hk = hash_u32(h ^ (k as u32).wrapping_mul(0x045d_9f3b));
                    let q =
                        base_p + Vec2::new((unit(hk) - 0.5) * 75.0, (unit(hk ^ 9) - 0.5) * 100.0);
                    if river_beach_weight(q.x, q.y) <= 0.50 && ctx.clear_bank(q, 20.0) {
                        let scale = 0.85 + 0.55 * unit(hk ^ 0x55);
                        let z = ctx.ground(q, 14.0 * scale) - 8.0;
                        reeds.push(Scattered {
                            kind: PropKind::RiverReeds,
                            pos: q.extend(z),
                            angles: [0.0, (unit(hk ^ 0x66) * 360.0).round(), 0.0],
                            scale: (scale * 100.0).round() / 100.0,
                            priority: hash_u32(hk ^ 0x77),
                        });
                    }
                }
            }
        }
        y_r += 130.0;
        r_idx += 1;
    }
    thin(&mut reeds, MAX_REEDS);
    reeds
}
