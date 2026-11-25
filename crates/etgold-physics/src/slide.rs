//! Exact Rust port of id Tech 3 / W:ET `bg_slidemove.c`:
//! velocity clipping (`OVERCLIP = 1.001`), multi-plane slide movement, and 18-unit stair stepping.

use glam::Vec3;

use crate::pmove::{PmoveConfig, PmovePlayerState, PmoveWorld};

/// Velocity overbounce factor preventing numerical plane re-penetration (`OVERCLIP` in `bg_pmove.h`).
pub const OVERCLIP: f32 = 1.001;

/// Maximum simultaneous clip planes tracked during a single slide move (`MAX_CLIP_PLANES`).
pub const MAX_CLIP_PLANES: usize = 5;

/// Maximum collision iterations per slide move (`numbumps` in `PM_SlideMove`).
const MAX_BUMPS: usize = 4;

/// Clip `in_vel` along the plane defined by unit `normal` using `overbounce` (`PM_ClipVelocity`).
///
/// Exact port of id Tech 3 `PM_ClipVelocity`.
#[inline]
#[must_use]
pub fn pm_clip_velocity(in_vel: Vec3, normal: Vec3, overbounce: f32) -> Vec3 {
    let mut backoff = in_vel.dot(normal);
    if backoff < 0.0 {
        backoff *= overbounce;
    } else {
        backoff /= overbounce;
    }
    in_vel - normal * backoff
}

/// Move `ps.origin` along `ps.velocity` for `frametime` seconds, sliding smoothly along up to
/// [`MAX_CLIP_PLANES`] planes and optionally integrating trapezoidal gravity (`PM_SlideMove`).
///
/// Returns `true` if movement was clipped by at least one collision plane.
pub fn pm_slide_move<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    world: &W,
    gravity_accel: f32,
    frametime: f32,
    ground_normal: Option<Vec3>,
    trace_mask: u32,
    apply_gravity: bool,
) -> bool {
    let primal_velocity = ps.velocity;
    let mut end_velocity = ps.velocity;

    if apply_gravity {
        end_velocity.z -= gravity_accel * frametime;
        ps.velocity.z = (ps.velocity.z + end_velocity.z) * 0.5;
        if let Some(gn) = ground_normal {
            ps.velocity = pm_clip_velocity(ps.velocity, gn, OVERCLIP);
        }
    }

    let mut time_left = frametime;
    let mut planes = [Vec3::ZERO; MAX_CLIP_PLANES];
    let mut num_planes: usize = 0;

    // Never turn back into the ground plane we are already standing/sliding on.
    if let Some(gn) = ground_normal {
        planes[num_planes] = gn;
        num_planes += 1;
    }

    // Never turn completely back against the original velocity vector.
    let vel_dir = ps.velocity.normalize_or_zero();
    if vel_dir.length_squared() > 0.0 {
        planes[num_planes] = vel_dir;
        num_planes += 1;
    }

    let mut bump_count = 0;
    while bump_count < MAX_BUMPS {
        let end = ps.origin + ps.velocity * time_left;
        let trace = world.trace(ps.origin, end, ps.mins, ps.maxs, trace_mask);

        if trace.all_solid {
            // Entity is completely trapped in another solid; don't build up falling velocity.
            ps.velocity.z = 0.0;
            return true;
        }

        if trace.fraction > 0.0 {
            ps.origin = trace.end_pos;
        }

        if trace.fraction == 1.0 {
            break;
        }

        time_left -= time_left * trace.fraction;

        if num_planes >= MAX_CLIP_PLANES {
            // Shouldn't happen in valid geometry; halt cleanly.
            ps.velocity = Vec3::ZERO;
            return true;
        }

        // If this is the same plane we already hit, nudge velocity slightly along its normal
        // so floating-point imprecision does not lock us against the plane.
        let mut duplicate_plane = false;
        for existing in &planes[..num_planes] {
            if trace.plane_normal.dot(*existing) > 0.99 {
                ps.velocity += trace.plane_normal;
                duplicate_plane = true;
                break;
            }
        }
        if duplicate_plane {
            bump_count += 1;
            continue;
        }

        planes[num_planes] = trace.plane_normal;
        num_planes += 1;

        // Modify velocity so it parallels all of the clip planes.
        for (i, &plane_i) in planes[..num_planes].iter().enumerate() {
            let into = ps.velocity.dot(plane_i);
            if into >= 0.1 {
                continue;
            }

            let mut clip_velocity = pm_clip_velocity(ps.velocity, plane_i, OVERCLIP);
            let mut end_clip_velocity = pm_clip_velocity(end_velocity, plane_i, OVERCLIP);

            // Check if the clipped velocity enters a second plane.
            for (j, &plane_j) in planes[..num_planes].iter().enumerate() {
                if j == i || clip_velocity.dot(plane_j) >= 0.1 {
                    continue;
                }

                // Try clipping to the second plane as well.
                clip_velocity = pm_clip_velocity(clip_velocity, plane_j, OVERCLIP);
                end_clip_velocity = pm_clip_velocity(end_clip_velocity, plane_j, OVERCLIP);

                // If it now goes back into the first clip plane, slide along the crease between them.
                if clip_velocity.dot(plane_i) >= 0.0 {
                    continue;
                }

                let dir = plane_i.cross(plane_j).normalize_or_zero();
                let d = dir.dot(ps.velocity);
                clip_velocity = dir * d;

                let d_end = dir.dot(end_velocity);
                end_clip_velocity = dir * d_end;

                // Check if the crease enters a third clip plane (dead corner).
                for (k, &plane_k) in planes[..num_planes].iter().enumerate() {
                    if k == i || k == j {
                        continue;
                    }
                    if clip_velocity.dot(plane_k) >= 0.1 {
                        continue;
                    }
                    ps.velocity = Vec3::ZERO;
                    return true;
                }
            }

            ps.velocity = clip_velocity;
            end_velocity = end_clip_velocity;
            break;
        }

        bump_count += 1;
    }

    if apply_gravity {
        ps.velocity = end_velocity;
    }

    // Prevent tiny bounces from reversing velocity completely when stuck in an acute wedge.
    if bump_count > 0
        && primal_velocity.length_squared() > 0.0
        && ps.velocity.length_squared() < 1e-6
    {
        ps.velocity = Vec3::ZERO;
    }

    bump_count != 0
}

/// Slide move with automatic 18-unit stair step-up and step-down (`PM_StepSlideMove`).
///
/// Exact port of id Tech 3 / W:ET `PM_StepSlideMove`.
#[allow(clippy::too_many_arguments)]
pub fn pm_step_slide_move<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    world: &W,
    config: &PmoveConfig,
    gravity_accel: f32,
    frametime: f32,
    ground_normal: Option<Vec3>,
    trace_mask: u32,
    apply_gravity: bool,
) {
    let start_o = ps.origin;
    let start_v = ps.velocity;

    if !pm_slide_move(
        ps,
        world,
        gravity_accel,
        frametime,
        ground_normal,
        trace_mask,
        apply_gravity,
    ) {
        // Got exactly where we wanted on the first try without hitting anything.
        return;
    }

    // Check if there is walkable ground below the starting position.
    let down = Vec3::new(start_o.x, start_o.y, start_o.z - config.step_size);
    let down_trace = world.trace(start_o, down, ps.mins, ps.maxs, trace_mask);

    // Never step up when moving upward unless we are still over walkable ground.
    if ps.velocity.z > 0.0
        && (down_trace.fraction == 1.0 || down_trace.plane_normal.z < config.min_walk_normal)
    {
        return;
    }

    // Try stepping upward by `config.step_size` (default 18 units).
    let up = Vec3::new(start_o.x, start_o.y, start_o.z + config.step_size);
    let up_trace = world.trace(start_o, up, ps.mins, ps.maxs, trace_mask);
    if up_trace.all_solid {
        // Cannot step up (ceiling directly overhead).
        return;
    }

    let step_size = up_trace.end_pos.z - start_o.z;
    if step_size <= 0.0 {
        return;
    }

    // Save the non-stepped result in case stepping fails to make horizontal progress or lands
    // on an unwalkable steep slope while we were trying to climb.
    let down_o = ps.origin;
    let down_v = ps.velocity;

    // Slide forward from the elevated position.
    ps.origin = up_trace.end_pos;
    ps.velocity = start_v;

    pm_slide_move(
        ps,
        world,
        gravity_accel,
        frametime,
        ground_normal,
        trace_mask,
        apply_gravity,
    );

    // Push back down onto the step surface.
    let step_down = Vec3::new(ps.origin.x, ps.origin.y, ps.origin.z - step_size);
    let step_trace = world.trace(ps.origin, step_down, ps.mins, ps.maxs, trace_mask);
    if !step_trace.all_solid {
        ps.origin = step_trace.end_pos;
    }

    // If stepping landed on a non-walkable surface and made no additional horizontal progress,
    // revert to the original slide result.
    let stepped_horiz = (ps.origin.x - start_o.x).hypot(ps.origin.y - start_o.y);
    let normal_horiz = (down_o.x - start_o.x).hypot(down_o.y - start_o.y);
    if step_trace.fraction < 1.0
        && step_trace.plane_normal.z < config.min_walk_normal
        && stepped_horiz <= normal_horiz + 0.01
    {
        ps.origin = down_o;
        ps.velocity = down_v;
        return;
    }

    if step_trace.fraction < 1.0 {
        ps.velocity = pm_clip_velocity(ps.velocity, step_trace.plane_normal, OVERCLIP);
    }
}
