//! Exact Rust port of ET:Legacy `bg_slidemove.c`: velocity clipping (`OVERCLIP = 1.001`),
//! multi-plane slide movement, and 18-unit stair stepping with `EV_STEP_*` events.
//!
//! Every trace goes through [`pm_trace_all`] so prone and dead players clip their legs and head
//! boxes as well as the body (`PM_TraceAll`).

use glam::Vec3;

use crate::body::{pm_trace_all, pm_trace_head, pm_trace_legs};
use crate::pm_debug::print as dbg;
use crate::pm_events::{EV_STEP_4, EV_STEP_8, EV_STEP_12, EV_STEP_16, bg_add_predictable_event};
use crate::pmove::{EntityFlags, PmoveConfig, PmovePlayerState, PmoveWorld};

/// Velocity overbounce factor preventing numerical plane re-penetration (`OVERCLIP` in `bg_pmove.h`).
pub const OVERCLIP: f32 = 1.001;

/// Maximum simultaneous clip planes tracked during a single slide move (`MAX_CLIP_PLANES`).
pub const MAX_CLIP_PLANES: usize = 5;

/// Collision iterations per slide move (`numbumps` in `PM_SlideMove`).
const NUM_BUMPS: usize = 4;

/// Dead players trace with a square body box (`squareMaxs` in `bg_slidemove.c`).
pub const DEAD_SQUARE_MAXS: Vec3 = Vec3::new(18.0, 18.0, 16.0);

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

/// Move `ps.origin` along `ps.velocity` for `frametime` seconds, sliding along up to
/// [`MAX_CLIP_PLANES`] planes and optionally integrating trapezoidal gravity (`PM_SlideMove`).
///
/// Returns `true` if movement was clipped by at least one collision plane.
#[allow(clippy::too_many_lines)]
pub fn pm_slide_move<W: PmoveWorld + ?Sized>(
    ps: &mut PmovePlayerState,
    world: &W,
    gravity_accel: f32,
    frametime: f32,
    ground_normal: Option<Vec3>,
    trace_mask: u32,
    apply_gravity: bool,
) -> bool {
    let mut primal_velocity = ps.velocity;
    let mut end_velocity = Vec3::ZERO;

    if apply_gravity {
        end_velocity = ps.velocity;
        end_velocity.z -= gravity_accel * frametime;
        ps.velocity.z = (ps.velocity.z + end_velocity.z) * 0.5;
        primal_velocity.z = end_velocity.z;
        if let Some(gn) = ground_normal {
            // Slide along the ground plane.
            ps.velocity = pm_clip_velocity(ps.velocity, gn, OVERCLIP);
        }
    }

    let mut time_left = frametime;
    let mut planes = [Vec3::ZERO; MAX_CLIP_PLANES];
    let mut num_planes: usize = 0;

    // Never turn against the ground plane.
    if let Some(gn) = ground_normal {
        planes[num_planes] = gn;
        num_planes += 1;
    }

    // Never turn against original velocity (`VectorNormalize2` leaves zero vectors zero).
    planes[num_planes] = ps.velocity.normalize_or_zero();
    num_planes += 1;

    let mut num_bumps = NUM_BUMPS;
    let mut extra_bumps = 0;
    let mut bump_count = 0;
    while bump_count < num_bumps {
        // Calculate position we are trying to move to.
        let start = ps.origin;
        let end = start + ps.velocity * time_left;

        // See if we can make it there.
        let trace = pm_trace_all(ps, world, start, end, trace_mask);
        dbg(2, || {
            // Reference format plus the hit entity / plane (client-side extras).
            format!(
                "{} {} ({:.6} {:.6} {:.6}) ent={} n=({:.6} {:.6} {:.6})",
                i32::from(trace.all_solid),
                i32::from(trace.start_solid),
                trace.end_pos.x,
                trace.end_pos.y,
                trace.end_pos.z,
                trace.entity_num,
                trace.plane_normal.x,
                trace.plane_normal.y,
                trace.plane_normal.z
            )
        });

        if trace.all_solid {
            // Entity is completely trapped in another solid; don't build up falling damage, but
            // allow sideways acceleration.
            dbg(1, || "trappedinsolid".to_owned());
            ps.velocity.z = 0.0;
            return true;
        }

        if trace.fraction > 0.0 {
            // Actually covered some distance.
            ps.origin = trace.end_pos;
        }

        if trace.fraction == 1.0 {
            dbg(2, || {
                format!("moved the entire distance at bump {bump_count}")
            });
            break; // Moved the entire distance.
        }
        crate::pm_debug::touch(trace.entity_num);

        time_left -= time_left * trace.fraction;

        if num_planes >= MAX_CLIP_PLANES {
            // This shouldn't really happen.
            dbg(1, || {
                "MAX_CLIP_PLANES reached (this shouldn't really happen)".to_owned()
            });
            ps.velocity = Vec3::ZERO;
            return true;
        }

        // If this is the same plane we hit before, nudge velocity out along it, which fixes
        // some epsilon issues with non-axial planes.
        let duplicate = planes[..num_planes]
            .iter()
            .any(|p| trace.plane_normal.dot(*p) > 0.99);
        if duplicate {
            if extra_bumps == 0 {
                ps.velocity += trace.plane_normal;
                extra_bumps += 1;
                num_bumps += 1;
                dbg(1, || "planevelocitynudge".to_owned());
            } else {
                // Push up slightly to try to get unstuck.
                let here = ps.origin;
                let nudge = pm_trace_all(ps, world, here, here + trace.plane_normal, trace_mask);
                ps.origin = nudge.end_pos;
                dbg(1, || "planeoriginnudge".to_owned());
            }
            bump_count += 1;
            continue;
        }

        planes[num_planes] = trace.plane_normal;
        num_planes += 1;

        // Modify velocity so it parallels all of the clip planes; find a plane it enters.
        let active = &planes[..num_planes];
        for (i, &plane_i) in active.iter().enumerate() {
            let into = ps.velocity.dot(plane_i);
            if into >= 0.1 {
                continue; // Move doesn't interact with the plane.
            }

            // Slide along the plane.
            let mut clip_velocity = pm_clip_velocity(ps.velocity, plane_i, OVERCLIP);
            let mut end_clip_velocity = pm_clip_velocity(end_velocity, plane_i, OVERCLIP);

            // See if there is a second plane that the new move enters.
            for (j, &plane_j) in active.iter().enumerate() {
                if j == i {
                    continue;
                }
                if clip_velocity.dot(plane_j) >= 0.1 {
                    continue; // Move doesn't interact with the plane.
                }

                // Try clipping the move to the plane.
                clip_velocity = pm_clip_velocity(clip_velocity, plane_j, OVERCLIP);
                end_clip_velocity = pm_clip_velocity(end_clip_velocity, plane_j, OVERCLIP);

                // See if it goes back into the first clip plane.
                if clip_velocity.dot(plane_i) >= 0.0 {
                    continue;
                }

                // Slide the original velocity along the crease.
                let dir = plane_i.cross(plane_j).normalize_or_zero();
                clip_velocity = dir * dir.dot(ps.velocity);
                end_clip_velocity = dir * dir.dot(end_velocity);

                // See if there is a third plane the new move enters.
                let dead_corner = active
                    .iter()
                    .enumerate()
                    .any(|(k, &plane_k)| k != i && k != j && clip_velocity.dot(plane_k) < 0.1);
                if dead_corner {
                    // Stop dead at a triple plane interaction.
                    dbg(1, || "third plane interaction".to_owned());
                    ps.velocity = Vec3::ZERO;
                    return true;
                }
            }

            // If we have fixed all interactions, try another move.
            ps.velocity = clip_velocity;
            end_velocity = end_clip_velocity;
            break;
        }

        bump_count += 1;
    }

    if apply_gravity {
        ps.velocity = end_velocity;
    }

    // Don't change velocity if in a timer.
    if ps.pm_time != 0 {
        ps.velocity = primal_velocity;
    }

    bump_count != 0
}

/// Slide move with automatic stair step-up and step-down (`PM_StepSlideMove`).
///
/// Prone players step only when neither the legs nor the head box would land in solid, dead
/// players use a square body box, and successful steps raise `EV_STEP_4..16`.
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
        // We got exactly where we wanted to go first try.
        return;
    }
    dbg(1, || "stepping".to_owned());

    let step = config.step_size;
    let down = Vec3::new(start_o.x, start_o.y, start_o.z - step);
    let trace = pm_trace_all(ps, world, start_o, down, trace_mask);

    // Never step up when you still have up velocity.
    if ps.velocity.z > 0.0
        && (trace.fraction == 1.0 || trace.plane_normal.z < config.min_walk_normal)
    {
        dbg(1, || "up velocity can't step".to_owned());
        return;
    }

    let down_o = ps.origin;
    let down_v = ps.velocity;

    // Test the player position if they were a stepheight higher.
    let up = Vec3::new(start_o.x, start_o.y, start_o.z + step);
    let trace = pm_trace_all(ps, world, up, up, trace_mask);
    if trace.all_solid {
        dbg(1, || "bend can't step".to_owned());
        return; // Can't step up.
    }

    // Try slidemove from this position.
    ps.origin = up;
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

    // Push down the final amount.
    let here = ps.origin;
    let down = Vec3::new(here.x, here.y, here.z - step);

    // Check legs & head separately.
    if ps.eflags.contains(EntityFlags::PRONE) {
        let view_angles = ps.view_angles;
        let legs = pm_trace_legs(ps, world, here, down, None, view_angles, trace_mask, None);
        if legs.fraction < 1.0 {
            // Legs don't step, just fuzz.
            dbg(1, || "legs unsteppable".to_owned());
            ps.origin = down_o;
            ps.velocity = down_v;
            return;
        }
        let head = pm_trace_head(ps, world, here, down, None, view_angles, trace_mask);
        if head.fraction < 1.0 {
            dbg(1, || "head unsteppable".to_owned());
            ps.origin = down_o;
            ps.velocity = down_v;
            return;
        }
    }

    let maxs = if ps.eflags.contains(EntityFlags::DEAD) {
        DEAD_SQUARE_MAXS
    } else {
        ps.maxs
    };
    let trace = world.trace(ps.origin, down, ps.mins, maxs, trace_mask);
    if trace.fraction < 1.0 {
        crate::pm_debug::touch(trace.entity_num);
    }
    if !trace.all_solid {
        ps.origin = trace.end_pos;
    }
    if trace.fraction < 1.0 {
        ps.velocity = pm_clip_velocity(ps.velocity, trace.plane_normal, OVERCLIP);
    }

    // Use the step move.
    let delta = ps.origin.z - start_o.z;
    if delta > 2.0 {
        let event = if delta < 7.0 {
            EV_STEP_4
        } else if delta < 11.0 {
            EV_STEP_8
        } else if delta < 15.0 {
            EV_STEP_12
        } else {
            EV_STEP_16
        };
        bg_add_predictable_event(ps, event, 0);
    }
    dbg(1, || "stepped".to_owned());
}
