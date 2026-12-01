//! `BG_EvaluateTrajectory` / `BG_EvaluateTrajectoryDelta` (`bg_misc.c`), spline paths, beam
//! endpoints and packed `entityState_t.solid` bounds.

use super::*;

/// `BG_EvaluateTrajectory(tr, atTime, result, isAngle, splinePath)`: like
/// [`bg_evaluate_trajectory_with_gravity`], but `TR_SPLINE` / `TR_LINEAR_PATH` follow the map's
/// spline paths (`spline_path` = `entityState_t.effect2Time`, `is_angle` for `apos`). Unknown
/// or unlinked splines fall back to the linear `trBase + trDelta * frac` approximation.
#[must_use]
pub fn bg_evaluate_trajectory_ex(
    tr: &Trajectory,
    at_time_ms: i32,
    is_angle: bool,
    spline_path: i32,
    splines: &SplinePaths,
    gravity: f32,
) -> Vec3 {
    bg_evaluate_trajectory_ex_sub_ms(tr, at_time_ms, 0.0, is_angle, spline_path, splines, gravity)
}

/// [`bg_evaluate_trajectory_ex`] evaluated at `at_time_ms + sub_ms` (`sub_ms` in `[0.0, 1.0)`).
#[must_use]
pub fn bg_evaluate_trajectory_ex_sub_ms(
    tr: &Trajectory,
    at_time_ms: i32,
    sub_ms: f32,
    is_angle: bool,
    spline_path: i32,
    splines: &SplinePaths,
    gravity: f32,
) -> Vec3 {
    splines
        .evaluate_sub_ms(tr, at_time_ms, sub_ms, is_angle, spline_path)
        .unwrap_or_else(|| {
            bg_evaluate_trajectory_with_gravity_sub_ms(tr, at_time_ms, sub_ms, gravity)
        })
}

/// `BG_EvaluateTrajectory(&es->pos, time, .., qfalse, es->effect2Time)`.
#[must_use]
pub fn entity_origin_at(ent: &EntityState, at_time_ms: i32, splines: &SplinePaths) -> Vec3 {
    entity_origin_at_sub_ms(ent, at_time_ms, 0.0, splines)
}

/// [`entity_origin_at`] evaluated at `at_time_ms + sub_ms`.
#[must_use]
pub fn entity_origin_at_sub_ms(
    ent: &EntityState,
    at_time_ms: i32,
    sub_ms: f32,
    splines: &SplinePaths,
) -> Vec3 {
    bg_evaluate_trajectory_ex_sub_ms(
        &ent.pos,
        at_time_ms,
        sub_ms,
        false,
        ent.effect2_time,
        splines,
        DEFAULT_GRAVITY,
    )
}

/// `BG_EvaluateTrajectory(&es->apos, time, .., qtrue, es->effect2Time)`.
#[must_use]
pub fn entity_angles_at(ent: &EntityState, at_time_ms: i32, splines: &SplinePaths) -> Vec3 {
    entity_angles_at_sub_ms(ent, at_time_ms, 0.0, splines)
}

/// [`entity_angles_at`] evaluated at `at_time_ms + sub_ms`.
#[must_use]
pub fn entity_angles_at_sub_ms(
    ent: &EntityState,
    at_time_ms: i32,
    sub_ms: f32,
    splines: &SplinePaths,
) -> Vec3 {
    bg_evaluate_trajectory_ex_sub_ms(
        &ent.apos,
        at_time_ms,
        sub_ms,
        true,
        ent.effect2_time,
        splines,
        DEFAULT_GRAVITY,
    )
}

/// Start and end world points (id Tech 3 Z-up) of an `ET_BEAM` (`CG_Beam`) or `ET_BEAM_2`
/// (`CG_Beam_2` / `misc_beam`) entity at `at_time_ms`.
///
/// - `ET_BEAM_2`: evaluates `pos` with spline `effect1Time` and `apos` (as a world position,
///   `isAngle = qfalse`) with spline `effect2Time`; `origin2` is unused on `misc_beam`.
/// - `ET_BEAM`: uses `pos.trBase` and `origin2`.
#[must_use]
pub fn beam_endpoints_at(
    ent: &EntityState,
    at_time_ms: i32,
    splines: &SplinePaths,
) -> (Vec3, Vec3) {
    if ent.e_type == ET_BEAM_2 {
        let start = bg_evaluate_trajectory_ex(
            &ent.pos,
            at_time_ms,
            false,
            ent.effect1_time,
            splines,
            DEFAULT_GRAVITY,
        );
        let end = bg_evaluate_trajectory_ex(
            &ent.apos,
            at_time_ms,
            false,
            ent.effect2_time,
            splines,
            DEFAULT_GRAVITY,
        );
        (start, end)
    } else {
        (ent.pos.tr_base, ent.origin2)
    }
}

/// Exact id Tech 3 / W:ET `BG_EvaluateTrajectory` using [`DEFAULT_GRAVITY`] (`800.0`).
#[must_use]
pub fn bg_evaluate_trajectory(tr: &Trajectory, at_time_ms: i32) -> Vec3 {
    bg_evaluate_trajectory_with_gravity(tr, at_time_ms, DEFAULT_GRAVITY)
}

/// Exact id Tech 3 / W:ET `BG_EvaluateTrajectory` with an explicit `gravity` constant.
///
/// Supports `TR_STATIONARY`, `TR_INTERPOLATE`, `TR_LINEAR`, `TR_LINEAR_STOP`,
/// `TR_LINEAR_STOP_BACK`, `TR_SINE`, `TR_GRAVITY`, `TR_GRAVITY_LOW`, `TR_GRAVITY_FLOAT`,
/// `TR_GRAVITY_PAUSED`, `TR_ACCELERATE`, `TR_DECCELERATE`, `TR_SPLINE`, and `TR_LINEAR_PATH`.
#[must_use]
pub fn bg_evaluate_trajectory_with_gravity(tr: &Trajectory, at_time_ms: i32, gravity: f32) -> Vec3 {
    bg_evaluate_trajectory_with_gravity_sub_ms(tr, at_time_ms, 0.0, gravity)
}

/// [`bg_evaluate_trajectory_with_gravity`] evaluated at `at_time_ms + sub_ms` (`sub_ms` in
/// `[0.0, 1.0)`), subtracting integer timestamps before adding `sub_ms` so high-uptime servers
/// keep full `f32` precision.
#[must_use]
pub fn bg_evaluate_trajectory_with_gravity_sub_ms(
    tr: &Trajectory,
    at_time_ms: i32,
    sub_ms: f32,
    gravity: f32,
) -> Vec3 {
    let sub = if sub_ms.is_finite() { sub_ms } else { 0.0 };
    // Subtract in `i64` before casting to `f32`: repurposed/bit-packed `tr_time` fields (e.g.
    // `ET_EBS_FIRETEAM` / `ET_EBS_SHOUTCAST` or extreme timestamps) can differ from `at_time_ms`
    // by more than `i32::MAX`, while normal high-uptime timestamps keep full `f32` precision.
    let elapsed_ms = (i64::from(at_time_ms) - i64::from(tr.tr_time)) as f32 + sub;
    match tr.tr_type {
        TrajectoryType::Stationary
        | TrajectoryType::Interpolate
        | TrajectoryType::GravityPaused => tr.tr_base,
        TrajectoryType::Linear => {
            let delta_time = elapsed_ms * 0.001;
            tr.tr_base + tr.tr_delta * delta_time
        }
        TrajectoryType::LinearStop => {
            // `bg_misc.c` clamps to `trTime + trDuration` unconditionally: an idle `misc_mg42` /
            // AA gun spawns with `trDuration = 0` and `trDelta = angles`, so it must stay at
            // `trBase` instead of spinning at `angles` deg/sec.
            let clamped = elapsed_ms.min(tr.tr_duration as f32);
            let delta_time = (clamped * 0.001).max(0.0);
            tr.tr_base + tr.tr_delta * delta_time
        }
        TrajectoryType::LinearStopBack => {
            let mut clamped = elapsed_ms;
            if tr.tr_duration > 0 {
                clamped = clamped.min(tr.tr_duration as f32);
            }
            let delta_time = ((tr.tr_duration as f32 - clamped) * 0.001).max(0.0);
            tr.tr_base + tr.tr_delta * delta_time
        }
        TrajectoryType::Sine => {
            if tr.tr_duration <= 0 {
                return tr.tr_base;
            }
            let delta_time = elapsed_ms / tr.tr_duration as f32;
            let phase = (delta_time * TAU).sin();
            tr.tr_base + tr.tr_delta * phase
        }
        TrajectoryType::Gravity => {
            let delta_time = elapsed_ms * 0.001;
            let mut result = tr.tr_base + tr.tr_delta * delta_time;
            result.z -= 0.5 * gravity * delta_time * delta_time;
            result
        }
        TrajectoryType::GravityLow => {
            let delta_time = elapsed_ms * 0.001;
            let mut result = tr.tr_base + tr.tr_delta * delta_time;
            // Exact W:ET `TR_GRAVITY_LOW` uses 30% of default gravity.
            result.z -= 0.5 * (gravity * 0.3) * delta_time * delta_time;
            result
        }
        TrajectoryType::GravityFloat => {
            let delta_time = elapsed_ms * 0.001;
            let mut result = tr.tr_base + tr.tr_delta * delta_time;
            // Exact W:ET `TR_GRAVITY_FLOAT` (`bg_misc.c`): 20% gravity with linear `delta_time`.
            result.z -= 0.5 * (gravity * 0.2) * delta_time;
            result
        }
        TrajectoryType::Accelerate => {
            let mut delta_time = (elapsed_ms * 0.001).max(0.0);
            if tr.tr_duration > 0 {
                let max_dt = tr.tr_duration as f32 * 0.001;
                delta_time = delta_time.min(max_dt);
            }
            // Constant acceleration from rest: p(t) = p0 + 0.5 * a * t^2
            // (matches W:ET `TR_ACCELERATE` where trDelta encodes acceleration / target velocity).
            let accel = if tr.tr_duration > 0 {
                tr.tr_delta / (tr.tr_duration as f32 * 0.001)
            } else {
                tr.tr_delta
            };
            tr.tr_base + accel * (0.5 * delta_time * delta_time)
        }
        TrajectoryType::Decelerate => {
            let mut delta_time = (elapsed_ms * 0.001).max(0.0);
            if tr.tr_duration > 0 {
                let duration_s = tr.tr_duration as f32 * 0.001;
                delta_time = delta_time.min(duration_s);
                // Smoothly decelerate from initial velocity `tr_delta` to 0 over `tr_duration`:
                // v(t) = v0 * (1 - t / T), p(t) = p0 + v0 * t - 0.5 * (v0 / T) * t^2.
                tr.tr_base + tr.tr_delta * (delta_time - 0.5 * delta_time * delta_time / duration_s)
            } else {
                tr.tr_base + tr.tr_delta * delta_time
            }
        }
        TrajectoryType::Spline | TrajectoryType::LinearPath => {
            if tr.tr_duration <= 0 {
                return tr.tr_base;
            }
            let frac = (elapsed_ms / tr.tr_duration as f32).clamp(0.0, 1.0);
            tr.tr_base + tr.tr_delta * frac
        }
    }
}

/// Exact id Tech 3 / W:ET `BG_EvaluateTrajectoryDelta` (instantaneous velocity in units/sec)
/// using [`DEFAULT_GRAVITY`] (`800.0`).
#[must_use]
pub fn bg_evaluate_trajectory_delta(tr: &Trajectory, at_time_ms: i32) -> Vec3 {
    bg_evaluate_trajectory_delta_with_gravity(tr, at_time_ms, DEFAULT_GRAVITY)
}

/// Exact id Tech 3 / W:ET `BG_EvaluateTrajectoryDelta` with an explicit `gravity` constant.
#[must_use]
pub fn bg_evaluate_trajectory_delta_with_gravity(
    tr: &Trajectory,
    at_time_ms: i32,
    gravity: f32,
) -> Vec3 {
    let elapsed_ms = i64::from(at_time_ms) - i64::from(tr.tr_time);
    match tr.tr_type {
        TrajectoryType::Stationary
        | TrajectoryType::Interpolate
        | TrajectoryType::GravityPaused => Vec3::ZERO,
        TrajectoryType::Linear => tr.tr_delta,
        TrajectoryType::LinearStop => {
            if elapsed_ms < 0 || elapsed_ms > i64::from(tr.tr_duration) {
                Vec3::ZERO
            } else {
                tr.tr_delta
            }
        }
        TrajectoryType::LinearStopBack => {
            if elapsed_ms < 0 || (tr.tr_duration > 0 && elapsed_ms >= i64::from(tr.tr_duration)) {
                Vec3::ZERO
            } else {
                -tr.tr_delta
            }
        }
        TrajectoryType::Sine => {
            if tr.tr_duration <= 0 {
                return Vec3::ZERO;
            }
            let duration_s = tr.tr_duration as f32 * 0.001;
            let delta_time = elapsed_ms as f32 / tr.tr_duration as f32;
            let phase = (delta_time * TAU).cos() * (TAU / duration_s);
            tr.tr_delta * phase
        }
        TrajectoryType::Gravity => {
            let delta_time = elapsed_ms as f32 * 0.001;
            let mut vel = tr.tr_delta;
            vel.z -= gravity * delta_time;
            vel
        }
        TrajectoryType::GravityLow => {
            let delta_time = elapsed_ms as f32 * 0.001;
            let mut vel = tr.tr_delta;
            vel.z -= (gravity * 0.3) * delta_time;
            vel
        }
        TrajectoryType::GravityFloat => {
            let delta_time = elapsed_ms as f32 * 0.001;
            let mut vel = tr.tr_delta;
            vel.z -= (gravity * 0.2) * delta_time;
            vel
        }
        TrajectoryType::Accelerate => {
            if elapsed_ms < 0 {
                return Vec3::ZERO;
            }
            let delta_time = elapsed_ms as f32 * 0.001;
            if tr.tr_duration > 0 {
                let duration_s = tr.tr_duration as f32 * 0.001;
                if delta_time >= duration_s {
                    return Vec3::ZERO;
                }
                tr.tr_delta * (delta_time / duration_s)
            } else {
                tr.tr_delta * delta_time
            }
        }
        TrajectoryType::Decelerate => {
            if elapsed_ms < 0 {
                return Vec3::ZERO;
            }
            let delta_time = elapsed_ms as f32 * 0.001;
            if tr.tr_duration > 0 {
                let duration_s = tr.tr_duration as f32 * 0.001;
                if delta_time >= duration_s {
                    return Vec3::ZERO;
                }
                tr.tr_delta * (1.0 - delta_time / duration_s)
            } else {
                tr.tr_delta
            }
        }
        TrajectoryType::Spline | TrajectoryType::LinearPath => {
            if tr.tr_duration <= 0 || elapsed_ms < 0 || elapsed_ms >= i64::from(tr.tr_duration) {
                Vec3::ZERO
            } else {
                tr.tr_delta / (tr.tr_duration as f32 * 0.001)
            }
        }
    }
}

/// Decode a packed id Tech 3 `entityState_t.solid` integer into `(mins, maxs)` AABB bounds.
///
/// Returns `None` when `solid == 0` (non-solid) or `solid == SOLID_BMODEL` (`0xffffff`, inline BSP
/// brush submodel).
#[must_use]
pub fn decode_packed_solid_bounds(solid: i32) -> Option<(Vec3, Vec3)> {
    if solid <= 0 || solid == SOLID_BMODEL {
        return None;
    }
    let x = (solid & 255) as f32;
    let zd = ((solid >> 8) & 255) as f32;
    let zu = (((solid >> 16) & 255) - 32) as f32;
    Some((Vec3::new(-x, -x, -zd), Vec3::new(x, x, zu)))
}

/// Encode `(mins, maxs)` into a packed id Tech 3 `entityState_t.solid` integer (for tests & tools).
#[must_use]
pub fn encode_packed_solid_bounds(mins: Vec3, maxs: Vec3) -> i32 {
    let x = (maxs.x.round() as i32).clamp(1, 255);
    let zd = ((-mins.z).round() as i32).clamp(1, 255);
    let zu = ((maxs.z.round() as i32) + 32).clamp(1, 255);
    x | (zd << 8) | (zu << 16)
}
