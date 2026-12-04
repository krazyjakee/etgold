//! Local wall-follow detours for bots pinned against geometry their path runs through.
//!
//! The baked navmesh is coarse on large terrain worlds (Iron Valley rasterizes at 192u cells), so
//! thin walls, revetments and building sides can sit inside walkable polygons and the funnel path
//! runs straight through them; re-running A* just returns the same path. When a bot is stuck this
//! probes the real collision world with player-hull traces, walks along the blocking surface to
//! find where the way toward the waypoint opens up, and returns waypoints that go around it.

use etgold_physics::{CollisionWorld, MASK_PLAYERSOLID};
use glam::{Vec2, Vec3};

/// Player hull for probing: W:ET standing XY extents (slightly shrunk so a hull already touching
/// the wall doesn't start solid), feet lifted one `STEPSIZE` so small steps and slopes pass.
const PROBE_MINS: Vec3 = Vec3::new(-17.0, -17.0, -24.0 + 18.0);
const PROBE_MAXS: Vec3 = Vec3::new(17.0, 17.0, 40.0);
/// Horizontal probe step along a surface (Quake units).
const STEP: f32 = 64.0;
/// Maximum distance walked along the blocking surface on each side.
const MAX_FOLLOW: f32 = 1_024.0;
/// Clear run toward the waypoint required to call a side point "around the obstacle".
const CLEAR_AHEAD: f32 = 96.0;
/// Largest drop accepted per probe step (anything deeper is treated as a ledge).
const MAX_DROP: f32 = 64.0;

/// Sweep the probe hull `dist` units from grounded `from` along unit XY `dir`, then settle it back
/// onto the ground. `None` if blocked or the step would walk off a ledge.
fn walk(world: &dyn CollisionWorld, from: Vec3, dir: Vec2, dist: f32) -> Option<Vec3> {
    let end = from + dir.extend(0.0) * dist;
    let tr = world.box_trace(from, end, PROBE_MINS, PROBE_MAXS, 0, MASK_PLAYERSOLID);
    if tr.start_solid || tr.all_solid || tr.fraction < 1.0 {
        return None;
    }
    let down = world.box_trace(
        end,
        end - Vec3::new(0.0, 0.0, MAX_DROP + 18.0),
        Vec3::new(-17.0, -17.0, -24.0),
        Vec3::new(17.0, 17.0, 40.0),
        0,
        MASK_PLAYERSOLID,
    );
    if down.start_solid || down.fraction >= 1.0 {
        return None;
    }
    Some(down.end_pos)
}

/// Walk in `STEP` increments (each re-grounded) for up to `dist` units.
fn walk_far(world: &dyn CollisionWorld, from: Vec3, dir: Vec2, dist: f32) -> Option<Vec3> {
    let mut p = from;
    let mut left = dist;
    while left > 0.5 {
        let d = left.min(STEP);
        p = walk(world, p, dir, d)?;
        left -= d;
    }
    Some(p)
}

/// Find waypoints that take a bot at `origin` around the obstacle blocking its way to `target`.
///
/// Returns `None` when the way ahead is not blocked by world geometry (the bot is stuck for
/// another reason) or no opening was found within [`MAX_FOLLOW`] on either side.
pub(super) fn find_wall_detour(
    world: &dyn CollisionWorld,
    origin: Vec3,
    target: Vec3,
) -> Option<[Vec3; 2]> {
    let to = Vec2::new(target.x - origin.x, target.y - origin.y);
    let dist = to.length();
    if !origin.is_finite() || !target.is_finite() || dist < 8.0 {
        return None;
    }
    let dir = to / dist;
    let ahead = dist.min(CLEAR_AHEAD);
    let blocked = world.box_trace(
        origin,
        origin + dir.extend(0.0) * ahead,
        PROBE_MINS,
        PROBE_MAXS,
        0,
        MASK_PLAYERSOLID,
    );
    if blocked.start_solid || blocked.all_solid || blocked.fraction >= 1.0 {
        return None;
    }
    // Follow the blocking surface: its tangent, or the perpendicular of the travel direction if
    // the hit normal is degenerate (e.g. a corner edge).
    let n = Vec2::new(blocked.plane_normal.x, blocked.plane_normal.y).normalize_or_zero();
    let tangent = if n == Vec2::ZERO {
        dir.perp()
    } else {
        n.perp()
    };
    // Back off the wall a little so side sweeps don't graze it.
    let start = if n == Vec2::ZERO {
        origin
    } else {
        walk(world, origin, n, 6.0).unwrap_or(origin)
    };

    let mut best: Option<(f32, [Vec3; 2])> = None;
    for side in [tangent, -tangent] {
        let mut p = start;
        let mut walked = 0.0;
        while walked < MAX_FOLLOW {
            let Some(next) = walk(world, p, side, STEP) else {
                break;
            };
            p = next;
            walked += STEP;
            let to_t = Vec2::new(target.x - p.x, target.y - p.y);
            let d_t = to_t.length();
            if d_t < 1.0 {
                best = Some((walked, [p, p]));
                break;
            }
            let fwd_dir = to_t / d_t;
            if let Some(beyond) = walk_far(world, p, fwd_dir, d_t.min(CLEAR_AHEAD)) {
                // Prefer the shorter way round; tie-break on remaining distance to the target.
                let cost = walked + d_t * 0.25;
                if best.is_none_or(|(c, _)| cost < c) {
                    best = Some((cost, [p, beyond]));
                }
                break;
            }
        }
    }
    best.map(|(_, pts)| pts)
}
