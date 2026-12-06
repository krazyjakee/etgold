//! Shared `bg_*` gameplay rules used across server, cgame, and client:
//! - Reinforcement wave seed constants and offset decoding (`bg_misc.c` / `CG_ParseReinforcementTimes`)
//! - Skill XP level thresholds (`skillLevels[NUM_SKILL_LEVELS]`)
//! - Scoped weapon sway (`ZOOM_PITCH_*` / `ZOOM_YAW_*`, `CalcMuzzlePoints`)
//! - Degree-space angle normalization and shortest-arc interpolation (`AngleNormalize*`, `LerpAngle`)

use glam::Vec3;

/// Number of reinforcement seed slots in `CS_REINFSEEDS` (`MAX_REINFSEEDS`).
pub const MAX_REINFSEEDS: usize = 8;

/// Random reinforcement wave offset range in seconds (`0..REINF_RANGE`, `REINF_RANGE`).
pub const REINF_RANGE: i32 = 16;

/// Allies seed-index bit shift in the first `CS_REINFSEEDS` token (`REINF_BLUEDELT`).
pub const REINF_BLUEDELT: u32 = 3;

/// Axis seed-index bit shift in the second `CS_REINFSEEDS` token (`REINF_REDDELT`).
pub const REINF_REDDELT: u32 = 2;

/// Prime multipliers for `CS_REINFSEEDS` wave offset encoding (`aReinfSeeds`, `bg_misc.c`).
pub const REINF_SEEDS: [i32; MAX_REINFSEEDS] = [11, 3, 13, 7, 2, 5, 1, 17];

/// Decode a single `CS_REINFSEEDS` value slot into a millisecond reinforcement wave offset
/// (`(raw_value / REINF_SEEDS[seed_index]) * 1000`), returning `None` when `seed_index` is out
/// of range. Uses saturating multiplication so untrusted configstrings cannot overflow.
#[inline]
#[must_use]
pub const fn reinf_seed_offset(raw_value: i32, seed_index: usize) -> Option<i32> {
    if seed_index >= MAX_REINFSEEDS {
        return None;
    }
    Some((raw_value / REINF_SEEDS[seed_index]).saturating_mul(1000))
}

/// XP thresholds for W:ET skill levels 1..=4 in standard `etmain` (`skillLevels[NUM_SKILL_LEVELS]`).
pub const SKILL_XP_THRESHOLDS: [i32; 4] = [20, 50, 90, 140];

/// Compute skill level (`0..=4`) for an integer skill XP total (`BG_CheckSkillLevel`).
#[inline]
#[must_use]
pub const fn skill_level_for_xp(xp: i32) -> u8 {
    if xp >= SKILL_XP_THRESHOLDS[3] {
        4
    } else if xp >= SKILL_XP_THRESHOLDS[2] {
        3
    } else if xp >= SKILL_XP_THRESHOLDS[1] {
        2
    } else if xp >= SKILL_XP_THRESHOLDS[0] {
        1
    } else {
        0
    }
}

/// Compute skill level (`0..=4`) for a floating-point `sess.skillpoints` XP total
/// (`BG_CheckSkillLevel`).
#[inline]
#[must_use]
pub fn skill_level_for_xp_f32(xp: f32) -> i32 {
    if xp >= SKILL_XP_THRESHOLDS[3] as f32 {
        4
    } else if xp >= SKILL_XP_THRESHOLDS[2] as f32 {
        3
    } else if xp >= SKILL_XP_THRESHOLDS[1] as f32 {
        2
    } else if xp >= SKILL_XP_THRESHOLDS[0] as f32 {
        1
    } else {
        0
    }
}

/// Scope pitch sway amplitude per unit of normalized `aimSpreadScale` (`ZOOM_PITCH_AMPLITUDE`).
pub const ZOOM_PITCH_AMPLITUDE: f32 = 0.13;
/// Scope pitch sway frequency in Hz (`ZOOM_PITCH_FREQUENCY`).
pub const ZOOM_PITCH_FREQUENCY: f64 = 0.24;
/// Minimum settled scope pitch sway amplitude in degrees (`ZOOM_PITCH_MIN_AMPLITUDE`).
pub const ZOOM_PITCH_MIN_AMPLITUDE: f32 = 0.1;
/// Scope yaw sway amplitude per unit of normalized `aimSpreadScale` (`ZOOM_YAW_AMPLITUDE`).
pub const ZOOM_YAW_AMPLITUDE: f32 = 0.7;
/// Scope yaw sway frequency in Hz (`ZOOM_YAW_FREQUENCY`).
pub const ZOOM_YAW_FREQUENCY: f64 = 0.12;
/// Minimum settled scope yaw sway amplitude in degrees (`ZOOM_YAW_MIN_AMPLITUDE`).
pub const ZOOM_YAW_MIN_AMPLITUDE: f32 = 0.2;

/// `g_weapon.c` `CalcMuzzlePoints` / `CG_OffsetFirstPersonView`: apply scoped weapon sway
/// driven by `aim_spread_scale` (`ps.aimSpreadScale`, `0..=255`) and `level_time` (ms).
#[must_use]
pub fn scoped_sway_angles(angles: Vec3, aim_spread_scale: i32, level_time: i32) -> Vec3 {
    let scale = aim_spread_scale as f32 / 255.0;
    let seconds = f64::from(level_time) / 1000.0;
    let pitch_phase = seconds * ZOOM_PITCH_FREQUENCY * std::f64::consts::TAU;
    let yaw_phase = seconds * ZOOM_YAW_FREQUENCY * std::f64::consts::TAU;
    let pitch =
        (ZOOM_PITCH_AMPLITUDE * scale).max(ZOOM_PITCH_MIN_AMPLITUDE) * pitch_phase.sin() as f32;
    let yaw = (ZOOM_YAW_AMPLITUDE * scale).max(ZOOM_YAW_MIN_AMPLITUDE) * yaw_phase.sin() as f32;
    Vec3::new(angles.x + pitch, angles.y + yaw, angles.z)
}

/// Wrap an angle in degrees into `[0.0, 360.0)` (non-finite inputs map to `0.0`).
#[inline]
#[must_use]
pub fn angle_normalize_360(angle: f32) -> f32 {
    if !angle.is_finite() {
        return 0.0;
    }
    angle.rem_euclid(360.0)
}

/// Wrap an angle in degrees into `(-180.0, 180.0]` (non-finite inputs map to `0.0`).
#[inline]
#[must_use]
pub fn angle_normalize_180(angle: f32) -> f32 {
    let a = angle_normalize_360(angle);
    if a > 180.0 { a - 360.0 } else { a }
}

/// Linearly interpolate between `from` and `to` (degrees) along the shortest circular arc,
/// returning a normalized angle in `[0.0, 360.0)` (`LerpAngle`).
#[inline]
#[must_use]
pub fn lerp_angle(from: f32, to: f32, frac: f32) -> f32 {
    let mut delta = (to - from) % 360.0;
    if delta > 180.0 {
        delta -= 360.0;
    } else if delta <= -180.0 {
        delta += 360.0;
    }
    angle_normalize_360(from + delta * frac)
}

/// Exact id Tech 3 16-bit quantized `AngleNormalize360` (`q_math.c`).
#[inline]
#[must_use]
pub fn angle_normalize_360_q3(angle: f32) -> f32 {
    (360.0_f32 / 65536.0) * (((angle * (65536.0_f32 / 360.0)) as i32 & 65535) as f32)
}

/// Exact id Tech 3 16-bit quantized `AngleNormalize180` (`q_math.c`).
#[inline]
#[must_use]
pub fn angle_normalize_180_q3(angle: f32) -> f32 {
    let a = angle_normalize_360_q3(angle);
    if a > 180.0 { a - 360.0 } else { a }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reinf_seed_offset_decodes_valid_and_rejects_oob() {
        for (idx, &seed) in REINF_SEEDS.iter().enumerate() {
            assert_eq!(reinf_seed_offset(7 * seed, idx), Some(7_000));
        }
        assert_eq!(reinf_seed_offset(100, MAX_REINFSEEDS), None);
    }

    #[test]
    fn skill_level_thresholds_match_etmain() {
        for (xp, expected) in [
            (-5, 0),
            (0, 0),
            (19, 0),
            (20, 1),
            (49, 1),
            (50, 2),
            (89, 2),
            (90, 3),
            (139, 3),
            (140, 4),
            (500, 4),
        ] {
            assert_eq!(skill_level_for_xp(xp), expected);
            assert_eq!(skill_level_for_xp_f32(xp as f32), i32::from(expected));
        }
    }

    #[test]
    fn scoped_sway_respects_min_and_max_amplitude() {
        // At t = 2083 ms, yaw phase = 2.083 * 0.12 * 2π ≈ π/2 (sin ≈ 1.0).
        let settled = scoped_sway_angles(Vec3::ZERO, 0, 2083);
        let moving = scoped_sway_angles(Vec3::ZERO, 255, 2083);
        assert!((settled.y - ZOOM_YAW_MIN_AMPLITUDE).abs() < 1e-3);
        assert!((moving.y - ZOOM_YAW_AMPLITUDE).abs() < 1e-3);
        assert!(settled.x.abs() <= ZOOM_PITCH_MIN_AMPLITUDE + 1e-6);
    }

    #[test]
    fn angle_helpers_wrap_shortest_arc() {
        assert_eq!(angle_normalize_360(-90.0), 270.0);
        assert_eq!(angle_normalize_360(f32::NAN), 0.0);
        assert_eq!(angle_normalize_180(270.0), -90.0);
        assert_eq!(angle_normalize_180(180.0), 180.0);
        assert!((lerp_angle(350.0, 10.0, 0.5) - 0.0).abs() < 1e-5);
        assert!((lerp_angle(10.0, 350.0, 0.5) - 0.0).abs() < 1e-5);
    }
}
