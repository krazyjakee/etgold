//! Local wall-follow detours for bots pinned against geometry their path runs through.
//!
//! The baked navmesh is coarse on large terrain worlds such as Iron Valley, so
//! thin walls, revetments and building sides can sit inside walkable polygons and the funnel path
//! runs straight through them; re-running A* just returns the same path. When a bot is stuck this
//! probes the real collision world with player-hull traces, walks along the blocking surface to
//! find where the way toward the waypoint opens up, and returns waypoints that go around it.
//!
//! Static world traces miss linked entities such as parked vehicles and destructible gates.
//! [`find_hull_detour`] routes around their oriented footprints.

use etgold_bsp::{
    NAV_AREA_LADDER, NAV_AREA_MINEABLE, NAV_AREA_OUTDOOR, NAV_AREA_PRONE, NAV_AREA_ROAD_VEHICLE,
    NAV_AREA_STAIR, NAV_AREA_WALKABLE, NAV_AREA_WATER,
};
use etgold_physics::{CollisionWorld, MASK_PLAYERSOLID, MASK_WATER};
use glam::{Vec2, Vec3};

use crate::bots::classic_modes::BspInlineEntityKind;
use crate::bots::path::NavWaypoint;
use crate::bots::runtime::observation::{BotPlayerObservation, BotWorldContext};
use crate::bots::runtime::{BotRuntime, PROACTIVE_WALL_PROBE_INTERVAL_MS, WALL_DETOUR_INTERVAL_MS};
use crate::bots::traversal::segment_intersects_aabb_3d;
use crate::objectives::BotMapObjective;

/// Player hull for probing: W:ET standing XY extents (slightly shrunk so a hull already touching
/// the wall doesn't start solid), feet lifted one `STEPSIZE` so small steps and slopes pass.
const PROBE_MINS: Vec3 = Vec3::new(-17.0, -17.0, -24.0 + 18.0);
const PROBE_MAXS: Vec3 = Vec3::new(17.0, 17.0, 40.0);
/// Sample ground every 32u, but space candidate turns farther apart to limit traces
/// and keep side waypoints outside the 28u arrival radius.
const STEP: f32 = 32.0;
const TURN_SPACING: f32 = 64.0;
/// Maximum distance walked along the blocking surface on each side.
const MAX_FOLLOW: f32 = 1_024.0;
/// Clear run toward the waypoint required to call a side point "around the obstacle".
const CLEAR_AHEAD: f32 = 96.0;
/// Largest drop accepted per probe step (anything deeper is treated as a ledge).
const MAX_DROP: f32 = 64.0;

/// Only skip ordinary ground corners. A door, gate or traversal link may require an action.
fn plain_ground(wp: NavWaypoint) -> bool {
    const GROUND: u32 = NAV_AREA_WALKABLE
        | NAV_AREA_ROAD_VEHICLE
        | NAV_AREA_STAIR
        | NAV_AREA_OUTDOOR
        | NAV_AREA_MINEABLE;
    wp.offmesh_link.is_none() && !wp.is_offmesh_exit && wp.area_flags & !GROUND == 0
}

/// Sweep the probe hull `dist` units from grounded `from` along unit XY `dir`, then settle it back
/// onto the ground. `None` if blocked or the step would walk off a ledge.
fn walk(world: &dyn CollisionWorld, from: Vec3, dir: Vec2, dist: f32) -> Option<Vec3> {
    walk_with_drop(world, from, dir, dist, MAX_DROP)
}

/// [`walk`] accepting a drop of up to `max_drop` units at the end of the step.
fn walk_with_drop(
    world: &dyn CollisionWorld,
    from: Vec3,
    dir: Vec2,
    dist: f32,
    max_drop: f32,
) -> Option<Vec3> {
    let end = from + dir.extend(0.0) * dist;
    let tr = world.box_trace(from, end, PROBE_MINS, PROBE_MAXS, 0, MASK_PLAYERSOLID);
    if tr.start_solid || tr.all_solid || tr.fraction < 1.0 {
        return None;
    }
    let down = world.box_trace(
        // Restore the full hull from step height. Starting it at the previous floor
        // height embeds the feet in even a gentle uphill grade.
        end + Vec3::Z * 18.0,
        end - Vec3::Z * max_drop,
        Vec3::new(-17.0, -17.0, -24.0),
        Vec3::new(17.0, 17.0, 40.0),
        0,
        MASK_PLAYERSOLID,
    );
    if down.start_solid
        || down.all_solid
        || down.fraction >= 1.0
        || down.plane_normal.z < etgold_nav::DEFAULT_MIN_WALK_NORMAL
    {
        return None;
    }
    // Detours become walking waypoints. Even if the bot is already wet, a
    // grounded probe must not follow a submerged ramp down to the riverbed.
    // Leave waist-deep crossings to swim navigation and find_bank_exit.
    if world.point_contents(down.end_pos + Vec3::Z * 4.0, 0) & MASK_WATER != 0 {
        return None;
    }
    Some(down.end_pos)
}

/// Walk in `STEP` increments (each re-grounded) for up to `dist` units.
fn walk_far(world: &dyn CollisionWorld, from: Vec3, dir: Vec2, dist: f32) -> Option<Vec3> {
    walk_far_with_drop(world, from, dir, dist, MAX_DROP)
}

/// [`walk_far`] accepting a drop of up to `max_drop` units per step.
fn walk_far_with_drop(
    world: &dyn CollisionWorld,
    from: Vec3,
    dir: Vec2,
    dist: f32,
    max_drop: f32,
) -> Option<Vec3> {
    // Only local approaches use collision walking. Long trips belong to the path queue.
    if !dist.is_finite() || dist > 4096.0 {
        return None;
    }
    let mut p = from;
    let mut left = dist;
    while left > 0.5 {
        let d = left.min(STEP);
        p = walk_with_drop(world, p, dir, d, max_drop)?;
        left -= d;
    }
    Some(p)
}

/// Look for a wall along a squad member's sector. Leave room for the player hull,
/// and walk the entire approach so a wall across a drop cannot attract a follower.
pub(super) fn squad_stand_point(
    world: &dyn CollisionWorld,
    anchor: Vec3,
    dir: Vec2,
) -> Option<(Vec3, Option<Vec2>)> {
    let end = anchor + dir.extend(0.0) * 224.0;
    let tr = world.box_trace(anchor, end, PROBE_MINS, PROBE_MAXS, 0, MASK_PLAYERSOLID);
    if tr.start_solid || tr.all_solid {
        return None;
    }
    let wall = (tr.fraction < 1.0 && tr.plane_normal.z.abs() < 0.25)
        .then(|| tr.plane_normal.truncate().normalize_or_zero());
    let distance = if wall.is_some() {
        tr.fraction * 224.0 - 12.0
    } else {
        144.0
    };
    if distance < 96.0 {
        return None;
    }
    let pos = walk_far_with_drop(world, anchor, dir, distance, 18.0)?;
    Some((pos, wall))
}

/// Returns `true` when a grounded bot at `origin` can walk straight to `target` without hitting
/// static world geometry (walls, revetments, buildings) or stepping off a ledge.
///
/// Stops slightly short of `target` so destinations sitting right beside a wall or prop still
/// pass while any intervening wall blocks the sweep.
pub(super) fn direct_walk_clear(world: &dyn CollisionWorld, origin: Vec3, target: Vec3) -> bool {
    if !origin.is_finite() || !target.is_finite() {
        return false;
    }
    let to = Vec2::new(target.x - origin.x, target.y - origin.y);
    let dist = to.length();
    if dist <= 18.0 {
        return (target.z - origin.z).abs() <= MAX_DROP;
    }
    walk_far(world, origin, to / dist, (dist - 12.0).max(8.0))
        .is_some_and(|end| (end.z - target.z).abs() <= MAX_DROP)
}

/// Leave a dead end even when the path queue keeps returning the same last polygon.
/// Walk toward the real objective from a short path, but change heading if the
/// bot was already walking into an obstacle. Vary the preferred side over time.
pub(super) fn find_foot_escape(
    ctx: &BotWorldContext<'_>,
    obs: &BotPlayerObservation,
    goal: Vec3,
    blocked: bool,
) -> Option<Vec3> {
    let origin = obs.origin;
    if !origin.is_finite() || !goal.is_finite() {
        return None;
    }
    let to_goal = (goal - origin).truncate();
    let forward = to_goal.normalize_or(Vec2::X);
    let side = if (obs.slot_idx ^ (ctx.level_time_ms / 4_000) as usize) & 1 == 0 {
        forward.perp()
    } else {
        -forward.perp()
    };
    let hulls = nearby_hulls(ctx, origin, SEARCH_RADIUS, None);
    for distance in [192.0_f32, 96.0] {
        for dir in [
            forward,
            (forward + side).normalize(),
            (forward - side).normalize(),
            side,
            -side,
            (side - forward).normalize(),
            (-side - forward).normalize(),
            -forward,
        ] {
            let length = if dir == forward {
                distance.min(to_goal.length())
            } else {
                distance
            };
            if length < 64.0 || (blocked && dir == forward) {
                continue;
            }
            let Some(end) = walk_far(ctx.world, origin, dir, length) else {
                continue;
            };
            if hulls.iter().any(|h| {
                // A bot pressed against a hull is already inside its clearance
                // margin. Allow it to step out through the nearest edge.
                if h.blocks_point(origin) {
                    let outward = h.push_out(origin.truncate()) - origin.truncate();
                    outward.dot(dir) <= 0.0 || h.blocks_point(end)
                } else {
                    h.blocks_segment(origin, end)
                }
            }) {
                continue;
            }
            // Static world sweeps do not see a teammate plugging the doorway.
            let occupied = ctx.players.iter().any(|p| {
                let rel = p.origin - origin;
                let along = rel.truncate().dot(dir);
                p.slot_idx != obs.slot_idx
                    && p.alive
                    && rel.z.abs() < 64.0
                    && along > 0.0
                    && along < length + 36.0
                    && rel.truncate().perp_dot(dir).abs() < 36.0
            });
            if !occupied {
                return Some(end);
            }
        }
    }
    None
}

/// Horizontal lookahead distance (Quake units) when probing for a blocking wall ahead.
const WALL_LOOKAHEAD: f32 = 160.0;
/// Maximum distance backed away along the blocking surface normal to escape U-shaped bays/corners.
const MAX_BACKOFF: f32 = 384.0;
/// Maximum side follow distance from a backed-off point when escaping a U-shaped bay/corner.
const MAX_BACKOFF_FOLLOW: f32 = 512.0;

/// Find waypoints that take a bot at `origin` around the obstacle blocking its way to `target`.
///
/// Returns `None` when the way ahead is not blocked by world geometry (the bot is stuck for
/// another reason) or no opening was found within [`MAX_FOLLOW`] on either side (or via backing
/// out of a U-shaped bay / L-shaped corner).
#[cfg(test)]
pub(super) fn find_wall_detour(
    world: &dyn CollisionWorld,
    origin: Vec3,
    target: Vec3,
) -> Option<Vec<Vec3>> {
    find_wall_detour_budgeted(world, origin, target, None)
}

/// Find a wall detour. When `trace_budget` is `Some`, decrements the
/// remaining trace budget for probes performed and aborts early if the tick budget is exhausted.
pub(super) fn find_wall_detour_budgeted(
    world: &dyn CollisionWorld,
    origin: Vec3,
    target: Vec3,
    mut trace_budget: Option<&mut usize>,
) -> Option<Vec<Vec3>> {
    let to = Vec2::new(target.x - origin.x, target.y - origin.y);
    let dist = to.length();
    if !origin.is_finite() || !target.is_finite() || dist < 8.0 {
        return None;
    }
    if let Some(budget) = trace_budget.as_deref_mut() {
        if *budget < 2 {
            return None;
        }
        *budget -= 1;
    }
    let dir = to / dist;
    let ahead = dist.min(WALL_LOOKAHEAD);
    let end = origin + dir.extend(0.0) * ahead;
    let blocked = world.box_trace(origin, end, PROBE_MINS, PROBE_MAXS, 0, MASK_PLAYERSOLID);
    if blocked.start_solid || blocked.all_solid {
        return None;
    }
    // Fast-path unobstructed flat terrain: when the forward hull sweep is completely clear, a
    // single destination floor + water check catches the common open-ground case in 2 traces
    // instead of running the 5-step `walk_far` loop (10 traces).
    if blocked.fraction >= 1.0 {
        if let Some(budget) = trace_budget.as_deref_mut() {
            *budget = budget.saturating_sub(1);
        }
        let down = world.box_trace(
            end + Vec3::Z * 18.0,
            end - Vec3::Z * MAX_DROP,
            Vec3::new(-17.0, -17.0, -24.0),
            Vec3::new(17.0, 17.0, 40.0),
            0,
            MASK_PLAYERSOLID,
        );
        if !down.start_solid
            && !down.all_solid
            && down.fraction < 1.0
            && down.plane_normal.z >= etgold_nav::DEFAULT_MIN_WALK_NORMAL
            && (down.end_pos.z - origin.z).abs() <= 18.0
            && (world.point_contents(down.end_pos + Vec3::Z * 4.0, 0) & MASK_WATER) == 0
        {
            return None;
        }
    }
    // A horizontal sweep can hit an ordinary uphill road, or clear a drop straight
    // into the river. Check the actual grade and footing along the approach.
    if blocked.plane_normal.z >= etgold_nav::DEFAULT_MIN_WALK_NORMAL || blocked.fraction >= 1.0 {
        let walk_traces = ((ahead / STEP).ceil() as usize).saturating_mul(2);
        if let Some(budget) = trace_budget.as_deref_mut() {
            if *budget < walk_traces {
                return None;
            }
            *budget -= walk_traces;
        }
        if walk_far(world, origin, dir, ahead).is_some() {
            return None;
        }
    }
    if let Some(budget) = trace_budget.as_deref()
        && *budget == 0
    {
        return None;
    }
    let clear_dist = blocked.fraction * ahead + CLEAR_AHEAD;
    // Follow the blocking surface: its tangent, or the perpendicular of the travel direction if
    // the hit normal is degenerate (e.g. a corner edge).
    let n = if blocked.fraction < 1.0 {
        blocked.plane_normal.truncate().normalize_or_zero()
    } else {
        -dir
    };
    let tangent = if n == Vec2::ZERO {
        dir.perp()
    } else {
        n.perp()
    };
    // Back off the wall a little so side sweeps don't graze it.
    let start = if n == Vec2::ZERO {
        origin
    } else {
        if let Some(budget) = trace_budget.as_deref_mut() {
            if *budget < 2 {
                return None;
            }
            *budget -= 2;
        }
        walk(world, origin, n, 6.0).unwrap_or(origin)
    };

    // Bound speculative forward walks across both sides and all backoff attempts.
    // Long unbroken cliffs otherwise incur the full nested search for every bot.
    let initial_steps = trace_budget
        .as_deref()
        .map_or(256, |b| ((*b / 2).min(256)) as i32);
    let mut steps_left = initial_steps;
    let turn_steps = (TURN_SPACING / STEP).ceil() as i32;
    let probe_tangents = |from: Vec3,
                          max_follow: f32,
                          clearance: f32,
                          steps_left: &mut i32|
     -> Option<(f32, [Vec3; 2])> {
        let mut best: Option<(f32, [Vec3; 2])> = None;
        for side in [tangent, -tangent] {
            let mut p = from;
            let mut walked = 0.0;
            while walked < max_follow && *steps_left >= turn_steps {
                *steps_left -= turn_steps;
                let Some(next) = walk_far(world, p, side, TURN_SPACING) else {
                    break;
                };
                p = next;
                walked += TURN_SPACING;
                let to_t = Vec2::new(target.x - p.x, target.y - p.y);
                let d_t = to_t.length();
                if d_t < 1.0 {
                    best = Some((walked, [p, p]));
                    break;
                }
                let probe_dist = d_t.min(clearance);
                let steps = (probe_dist / STEP).ceil() as i32;
                if steps > *steps_left {
                    return best;
                }
                *steps_left -= steps;
                let fwd_dir = to_t / d_t;
                // A patient just behind a thin wall leaves no room for a diagonal
                // turn. Cross the end of the wall squarely, then turn back.
                let around_corner = || {
                    let depth = (target - p).truncate().dot(-n);
                    if !(32.0..=192.0).contains(&depth) {
                        return None;
                    }
                    let cost = ((depth + d_t) / STEP).ceil() as i32 + 2;
                    if cost > *steps_left {
                        return None;
                    }
                    *steps_left -= cost;
                    let beyond = walk_far(world, p, -n, depth)?;
                    direct_walk_clear(world, beyond, target).then_some(beyond)
                };
                if let Some(beyond) = walk_far(world, p, fwd_dir, probe_dist).or_else(around_corner)
                {
                    // Prefer the shorter way round; tie-break on remaining distance to the target.
                    let cost = walked + d_t * 0.25;
                    if best.is_none_or(|(c, _)| cost < c) {
                        best = Some((cost, [p, beyond]));
                    }
                    break;
                }
            }
        }
        best
    };

    // Adjacent trunks may leave only a diagonal gap. Charge both grounded legs
    // against the same step budget as the tangent and backoff probes.
    let probe_gap = |steps_left: &mut i32| {
        if blocked.fraction >= 1.0 || blocked.fraction * ahead < TURN_SPACING {
            return None;
        }
        let length = TURN_SPACING * std::f32::consts::SQRT_2;
        let turn_steps = (length / STEP).ceil() as i32;
        for side in [dir.perp(), -dir.perp()] {
            if turn_steps > *steps_left {
                break;
            }
            *steps_left -= turn_steps;
            let diagonal = (dir + side).normalize_or_zero();
            let Some(turn) = walk_far(world, origin, diagonal, length) else {
                continue;
            };
            let remaining = (target - turn).truncate();
            let probe = remaining.length().min(clear_dist - TURN_SPACING);
            let exit_steps = (probe / STEP).ceil() as i32;
            if exit_steps > *steps_left {
                break;
            }
            *steps_left -= exit_steps;
            if let Some(exit) = walk_far(world, turn, remaining.normalize_or_zero(), probe) {
                return Some(vec![turn, exit]);
            }
        }
        None
    };

    let res = if let Some((_, [p, beyond])) =
        probe_tangents(start, MAX_FOLLOW, clear_dist, &mut steps_left)
    {
        Some(vec![p, beyond])
    } else if let Some(path) = probe_gap(&mut steps_left) {
        Some(path)
    } else {
        // Both tangents hit side walls (e.g. inside an HQ garage bay or sandbagged corner): back
        // away along the blocking surface normal (or opposite travel direction) until either the
        // way toward the target opens up or a side sweep clears the enclosure.
        let back_dir = if n != Vec2::ZERO { n } else { -dir };
        let mut b = start;
        let mut backed = 0.0;
        let mut escaped = None;
        while backed < MAX_BACKOFF && steps_left >= turn_steps {
            steps_left -= turn_steps;
            let Some(next_b) = walk_far(world, b, back_dir, TURN_SPACING) else {
                break;
            };
            b = next_b;
            backed += TURN_SPACING;
            let to_t = Vec2::new(target.x - b.x, target.y - b.y);
            let d_t = to_t.length();
            if d_t >= 1.0 {
                let fwd_dir = to_t / d_t;
                let probe_dist = d_t.min(clear_dist + backed);
                let steps = (probe_dist / STEP).ceil() as i32;
                if steps > steps_left {
                    break;
                }
                steps_left -= steps;
                if let Some(beyond) = walk_far(world, b, fwd_dir, probe_dist) {
                    escaped = Some(vec![b, beyond]);
                    break;
                }
            }
            if let Some((_, [p, beyond])) =
                probe_tangents(b, MAX_BACKOFF_FOLLOW, clear_dist + backed, &mut steps_left)
            {
                escaped = Some(vec![b, p, beyond]);
                break;
            }
        }
        escaped
    };
    if let Some(budget) = trace_budget {
        let steps_used = (initial_steps - steps_left).max(0) as usize;
        *budget = budget.saturating_sub(steps_used.saturating_mul(2));
    }
    res
}

/// A grounded wall-follow probe sinks to the riverbed. When pinned at the waterline,
/// look for a nearby walkable landing with chest clearance along the swim instead.
fn find_bank_exit(world: &dyn CollisionWorld, origin: Vec3, target: Vec3) -> Option<Vec3> {
    let forward = (target - origin).truncate().try_normalize()?;
    for angle in [0.0_f32, 35.0, -35.0, 65.0, -65.0, 90.0, -90.0] {
        let dir = Vec2::from_angle(angle.to_radians()).rotate(forward);
        for distance in [64.0, 128.0, 192.0, 256.0] {
            let end = origin + dir.extend(0.0) * distance;
            let down = world.box_trace(
                end + Vec3::Z * 48.0,
                end - Vec3::Z * 16.0,
                Vec3::new(-17.0, -17.0, -24.0),
                PROBE_MAXS,
                0,
                MASK_PLAYERSOLID,
            );
            if down.start_solid || down.all_solid {
                break;
            }
            if down.fraction >= 1.0
                || down.plane_normal.z < etgold_nav::DEFAULT_MIN_WALK_NORMAL
                || world.point_contents(down.end_pos + Vec3::Z * 4.0, 0) & MASK_WATER != 0
            {
                continue;
            }
            let swim = world.box_trace(
                origin,
                down.end_pos,
                Vec3::new(-17.0, -17.0, 4.0),
                PROBE_MAXS,
                0,
                MASK_PLAYERSOLID,
            );
            if !swim.start_solid && !swim.all_solid && swim.fraction >= 1.0 {
                return Some(down.end_pos);
            }
            break;
        }
    }
    None
}

/// Clearance kept between a vehicle hull and the player's centre: W:ET player half-width plus a
/// margin so the bot doesn't scrape the hull (and re-trigger stuck detection) on the way round.
pub(super) const VEHICLE_CLEARANCE: f32 = 17.0 + 20.0;
/// Inset applied to footprint tests so paths running exactly along the inflated edge don't count
/// as passing through it.
const FOOTPRINT_EPS: f32 = 1.0;
/// Drop accepted when stepping off a hull footprint the bot is standing inside (it may be on the
/// deck or a fender after dismounting).
const VEHICLE_DECK_DROP: f32 = 160.0;
/// Vertical slack (Quake units) when deciding whether a bot is level with a hull.
const VEHICLE_Z_SLACK: f32 = 48.0;

/// Yaw-only XY footprint of a vehicle hull, inflated by [`VEHICLE_CLEARANCE`].
#[derive(Debug, Clone, Copy)]
pub(in crate::bots::runtime) struct HullFootprint {
    center: Vec2,
    fwd: Vec2,
    left: Vec2,
    half: Vec2,
    z_min: f32,
    z_max: f32,
}

/// Precomputed world-space hull cached once per server tick across all bots so `sin_cos()` and
/// objective/vehicle/mover scans do not repeat per bot.
#[derive(Debug, Clone, Copy)]
pub(in crate::bots::runtime) struct TickHull {
    pub(super) footprint: HullFootprint,
    pub(super) origin_xy: Vec2,
    pub(super) vehicle_entity: Option<i32>,
    pub(super) is_classic_mover: bool,
    pub(super) obj_z_range: Option<(f32, f32)>,
}

impl HullFootprint {
    /// Footprint of local hull bounds `[mins, maxs]` placed at `origin` with hull yaw `yaw_deg`.
    /// `None` for non-finite input.
    pub(super) fn new(origin: Vec3, yaw_deg: f32, mins: Vec3, maxs: Vec3) -> Option<Self> {
        if !(origin.is_finite() && yaw_deg.is_finite() && mins.is_finite() && maxs.is_finite()) {
            return None;
        }
        let lo = mins.min(maxs);
        let hi = mins.max(maxs);
        let (sin, cos) = yaw_deg.to_radians().sin_cos();
        let fwd = Vec2::new(cos, sin);
        let left = fwd.perp();
        let local_center = (lo + hi) * 0.5;
        let center = origin.truncate() + fwd * local_center.x + left * local_center.y;
        let half = (hi - lo).truncate() * 0.5 + Vec2::splat(VEHICLE_CLEARANCE);
        Some(Self {
            center,
            fwd,
            left,
            half,
            z_min: origin.z + lo.z,
            z_max: origin.z + hi.z,
        })
    }

    fn to_local(self, p: Vec2) -> Vec2 {
        let d = p - self.center;
        Vec2::new(d.dot(self.fwd), d.dot(self.left))
    }

    fn to_world(self, l: Vec2) -> Vec2 {
        self.center + self.fwd * l.x + self.left * l.y
    }

    /// `true` when a player origin at height `z` is level with the hull (feet below its top,
    /// head above its base), including standing on it.
    fn level_with(&self, z: f32) -> bool {
        z > self.z_min - VEHICLE_Z_SLACK && z < self.z_max + VEHICLE_Z_SLACK
    }

    /// `true` when `p` (XY) lies strictly inside the inflated footprint.
    fn contains(&self, p: Vec2) -> bool {
        let l = self.to_local(p);
        l.x.abs() < self.half.x - FOOTPRINT_EPS && l.y.abs() < self.half.y - FOOTPRINT_EPS
    }

    /// `true` when a player at `pos` (Z-up) would stand inside the inflated footprint.
    pub(super) fn blocks_point(&self, pos: Vec3) -> bool {
        self.level_with(pos.z) && self.contains(pos.truncate())
    }

    /// `true` when segment `a -> b` (XY) passes through the inflated footprint's interior.
    fn segment_hits(&self, a: Vec2, b: Vec2) -> bool {
        let h = self.half - Vec2::splat(FOOTPRINT_EPS);
        if h.x <= 0.0 || h.y <= 0.0 {
            return false;
        }
        let la = self.to_local(a);
        let d = self.to_local(b) - la;
        // Liang–Barsky clip against the axis-aligned local box.
        let mut t0 = 0.0_f32;
        let mut t1 = 1.0_f32;
        for (p0, dp, ext) in [(la.x, d.x, h.x), (la.y, d.y, h.y)] {
            if dp.abs() < 1e-6 {
                if p0.abs() >= ext {
                    return false;
                }
                continue;
            }
            let (ta, tb) = ((-ext - p0) / dp, (ext - p0) / dp);
            t0 = t0.max(ta.min(tb));
            t1 = t1.min(ta.max(tb));
            if t0 >= t1 {
                return false;
            }
        }
        true
    }

    /// `true` when a bot at `origin` heading for `target` would walk into this hull.
    pub(super) fn blocks_segment(&self, origin: Vec3, target: Vec3) -> bool {
        self.level_with(origin.z)
            && (self.contains(origin.truncate())
                || self.segment_hits(origin.truncate(), target.truncate()))
    }

    /// Inflated footprint corners in counter-clockwise order.
    fn corners(&self) -> [Vec2; 4] {
        let h = self.half;
        [
            self.to_world(Vec2::new(h.x, h.y)),
            self.to_world(Vec2::new(-h.x, h.y)),
            self.to_world(Vec2::new(-h.x, -h.y)),
            self.to_world(Vec2::new(h.x, -h.y)),
        ]
    }

    /// Nearest point on the inflated footprint's boundary to an interior point `p`.
    fn push_out(&self, p: Vec2) -> Vec2 {
        let mut l = self.to_local(p);
        if self.half.x - l.x.abs() < self.half.y - l.y.abs() {
            l.x = self.half.x.copysign(l.x);
        } else {
            l.y = self.half.y.copysign(l.y);
        }
        self.to_world(l)
    }

    /// Squared XY distance from `p` to the footprint centre.
    fn center_dist_sq(&self, p: Vec2) -> f32 {
        self.center.distance_squared(p)
    }
}

/// Maximum distance to the centre of a hull considered for local recovery.
const SEARCH_RADIUS: f32 = 640.0;

pub(super) fn nearby_hulls(
    ctx: &BotWorldContext<'_>,
    origin: Vec3,
    radius: f32,
    ignore_vehicle: Option<i32>,
) -> Vec<HullFootprint> {
    let mut hulls: Vec<HullFootprint> = ctx
        .vehicles
        .iter()
        .filter(|v| {
            ignore_vehicle != Some(v.entity_num)
                && v.move_state.origin.truncate().distance(origin.truncate()) <= radius
        })
        .filter_map(|v| {
            HullFootprint::new(
                v.move_state.origin,
                v.move_state.hull_angles.y,
                v.spec.hull_mins,
                v.spec.hull_maxs,
            )
        })
        .collect();
    add_objective_hulls(&mut hulls, ctx.map_objectives, origin, radius);
    hulls
}

/// The work list also includes construction sites whose boxes describe the *future*
/// structure. Only a currently destroyable objective has its intact boxes in play.
fn add_objective_hulls(
    hulls: &mut Vec<HullFootprint>,
    objectives: &[BotMapObjective],
    origin: Vec3,
    radius: f32,
) {
    for obj in objectives {
        if !obj.destroyable_by.contains(&true)
            || obj.pos.truncate().distance_squared(origin.truncate()) > radius * radius
        {
            continue;
        }
        for &(mins, maxs) in &obj.solid_boxes {
            // Walk over bridge decks and steps, and pass underneath overhead structures.
            if obj.pos.z + maxs.z <= origin.z + PROBE_MINS.z
                || obj.pos.z + mins.z >= origin.z + PROBE_MAXS.z
            {
                continue;
            }
            if let Some(hull) = HullFootprint::new(obj.pos, obj.yaw_deg, mins, maxs) {
                hulls.push(hull);
            }
        }
    }
}

/// Find waypoints that take a bot at `origin` around a solid hull standing between it and
/// `target` (or that it is pressed against / standing on).
///
/// Candidate routes hug the inflated hull corners going either way round; the shortest whose legs
/// are walkable in the real collision world wins. Returns `None` when no hull blocks the way or no
/// walkable route was found (e.g. the vehicle is wedged against a wall on both sides).
pub(super) fn find_hull_detour(
    world: &dyn CollisionWorld,
    hulls: &[HullFootprint],
    origin: Vec3,
    target: Vec3,
) -> Option<Vec<Vec3>> {
    if !origin.is_finite() || !target.is_finite() {
        return None;
    }
    let o2 = origin.truncate();
    let hull = hulls
        .iter()
        .filter(|h| h.blocks_segment(origin, target))
        .min_by(|a, b| a.center_dist_sq(o2).total_cmp(&b.center_dist_sq(o2)))?;

    // A goal under the hull itself: aim for the nearest reachable spot beside it.
    let t2 = if hull.contains(target.truncate()) {
        hull.push_out(target.truncate())
    } else {
        target.truncate()
    };
    let start = if hull.contains(o2) {
        hull.push_out(o2)
    } else {
        o2
    };

    // Enumerate corner chains from `start`, going either way round, until `t2` is in view.
    let corners = hull.corners();
    let mut candidates: Vec<(f32, Vec<Vec2>)> = Vec::with_capacity(8);
    if !hull.segment_hits(start, t2) {
        candidates.push((o2.distance(start) + start.distance(t2), Vec::new()));
    }
    for first in 0..corners.len() {
        for step in [1, corners.len() - 1] {
            let mut chain: Vec<Vec2> = Vec::with_capacity(corners.len());
            let mut last = start;
            let mut len = o2.distance(start);
            let mut idx = first;
            for _ in 0..corners.len() {
                let c = corners[idx];
                if hull.segment_hits(last, c) {
                    break;
                }
                len += last.distance(c);
                chain.push(c);
                last = c;
                if !hull.segment_hits(c, t2) {
                    candidates.push((len + c.distance(t2), chain));
                    break;
                }
                idx = (idx + step) % corners.len();
            }
        }
    }
    candidates.sort_by(|a, b| a.0.total_cmp(&b.0));

    'candidate: for (_, chain) in candidates {
        let mut points = Vec::with_capacity(chain.len() + 1);
        let mut p = origin;
        if start != o2 {
            let leg = start - o2;
            let dist = leg.length();
            p = walk_far_with_drop(world, p, leg / dist, dist, VEHICLE_DECK_DROP)?;
            points.push(p);
        }
        for c in chain {
            let leg = c - p.truncate();
            let dist = leg.length();
            if dist < 0.5 {
                continue;
            }
            let Some(next) = walk_far(world, p, leg / dist, dist) else {
                continue 'candidate;
            };
            p = next;
            points.push(p);
        }
        // The final leg must at least start out clear toward the target.
        let to_t = t2 - p.truncate();
        let d_t = to_t.length();
        if d_t >= 1.0 && walk_far(world, p, to_t / d_t, d_t.min(CLEAR_AHEAD)).is_none() {
            continue;
        }
        if points.is_empty() {
            return None;
        }
        return Some(points);
    }
    None
}

impl BotRuntime {
    /// Precompute world-space [`HullFootprint`] entries (including `sin_cos()`) once per tick for
    /// all live vehicles, intact destructible objectives, and solid Classic `script_mover` brushes.
    pub(in crate::bots::runtime) fn rebuild_tick_hulls(&mut self, ctx: &BotWorldContext<'_>) {
        self.tick_hulls_scratch.clear();
        for v in ctx.vehicles {
            if let Some(fp) = HullFootprint::new(
                v.move_state.origin,
                v.move_state.hull_angles.y,
                v.spec.hull_mins,
                v.spec.hull_maxs,
            ) {
                self.tick_hulls_scratch.push(TickHull {
                    footprint: fp,
                    origin_xy: v.move_state.origin.truncate(),
                    vehicle_entity: Some(v.entity_num),
                    is_classic_mover: false,
                    obj_z_range: None,
                });
            }
        }
        for obj in ctx.map_objectives {
            if !obj.destroyable_by.contains(&true) {
                continue;
            }
            for &(mins, maxs) in &obj.solid_boxes {
                if let Some(fp) = HullFootprint::new(obj.pos, obj.yaw_deg, mins, maxs) {
                    self.tick_hulls_scratch.push(TickHull {
                        footprint: fp,
                        origin_xy: obj.pos.truncate(),
                        vehicle_entity: None,
                        is_classic_mover: false,
                        obj_z_range: Some((obj.pos.z + mins.z, obj.pos.z + maxs.z)),
                    });
                }
            }
        }
        if let Some(observer) = self.classic_observer.as_ref() {
            for (&model_idx, entry) in &observer.inline_models {
                if entry.kind != BspInlineEntityKind::ScriptMover {
                    continue;
                }
                let Some(tracked) = observer.tracked_brushes.get(&model_idx) else {
                    continue;
                };
                if !tracked.solid
                    || tracked.absmin.x >= tracked.absmax.x
                    || tracked.absmin.y >= tracked.absmax.y
                    || tracked.absmin.z >= tracked.absmax.z
                {
                    continue;
                }
                let center = (tracked.absmin + tracked.absmax) * 0.5;
                let half = (tracked.absmax - tracked.absmin) * 0.5;
                if let Some(fp) = HullFootprint::new(center, 0.0, -half, half) {
                    self.tick_hulls_scratch.push(TickHull {
                        footprint: fp,
                        origin_xy: center.truncate(),
                        vehicle_entity: None,
                        is_classic_mover: true,
                        obj_z_range: None,
                    });
                }
            }
        }
    }

    /// Returns `true` if a live solid Classic breakable (`func_explosive` glass/grate/crate)
    /// intersects `origin -> target`, meaning the bot should shoot/melee through it rather than
    /// wall-following around it.
    fn segment_blocked_by_classic_breakable(&self, origin: Vec3, target: Vec3) -> bool {
        if self.tick_classic_pure_breakables_scratch.is_empty() {
            return false;
        }
        let eye_off = Vec3::new(0.0, 0.0, 24.0);
        let pad = Vec3::splat(16.0);
        let start = origin + eye_off;
        let end = target + eye_off;
        for &(absmin, absmax) in &self.tick_classic_pure_breakables_scratch {
            if segment_intersects_aabb_3d(start, end, absmin - pad, absmax + pad).is_some() {
                return true;
            }
        }
        false
    }

    /// Lightweight lookahead probe before a bot actually stalls on a thin wall (HQ garage side
    /// wall, sandbag line, concrete revetment) that the coarse navmesh failed to carve out.
    pub(super) fn try_proactive_wall_detour(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        ctx: &BotWorldContext<'_>,
    ) -> bool {
        if obs.on_ladder || obs.water_level >= 2 {
            return false;
        }
        let remaining_budget = self.scheduler.remaining_detour_traces();
        if remaining_budget == 0 {
            return false;
        }
        let Some(brain) = self.brains.get_mut(&slot) else {
            return false;
        };
        if ctx
            .level_time_ms
            .saturating_sub(brain.last_proactive_wall_ms)
            < PROACTIVE_WALL_PROBE_INTERVAL_MS
            || ctx.level_time_ms.saturating_sub(brain.last_detour_ms) < WALL_DETOUR_INTERVAL_MS
        {
            return false;
        }
        brain.last_proactive_wall_ms = ctx.level_time_ms;
        let wp = {
            let Some(agent) = self.manager.agent(slot) else {
                return false;
            };
            if agent.locomotion.traversal().ride.is_active() {
                return false;
            }
            let Some(wp) = agent.locomotion.current_waypoint().filter(|wp| {
                wp.offmesh_link.is_none()
                    && !wp.is_offmesh_exit
                    && (wp.area_flags & (NAV_AREA_LADDER | NAV_AREA_WATER | NAV_AREA_PRONE)) == 0
            }) else {
                return false;
            };
            wp
        };
        if self.segment_blocked_by_classic_breakable(obs.origin, wp.pos) {
            return false;
        }
        let mut budget_left = remaining_budget;
        let points =
            find_wall_detour_budgeted(ctx.world, obs.origin, wp.pos, Some(&mut budget_left));
        self.scheduler
            .record_detour_traces(remaining_budget.saturating_sub(budget_left));
        let Some(points) = points else {
            return false;
        };
        if let Some(brain) = self.brains.get_mut(&slot) {
            brain.last_detour_ms = ctx.level_time_ms;
        }
        tracing::debug!(bot = slot, origin = ?obs.origin, ?points, "bot proactive wall detour");
        if let Some(agent) = self.manager.agent_mut(slot) {
            agent.locomotion.insert_detour(&points);
        }
        true
    }

    /// Splice a local wall-follow detour into a stuck bot's path when it is pinned against world
    /// geometry its path runs through (coarse navmesh cells swallow thin walls, so A* hands back
    /// the same path). Probes at most once per [`WALL_DETOUR_INTERVAL_MS`] per bot.
    pub(super) fn try_wall_detour(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        ctx: &BotWorldContext<'_>,
        ignore_vehicle: Option<i32>,
    ) -> bool {
        if obs.water_level < 2 && self.try_hull_detour(slot, obs, ctx, false, ignore_vehicle) {
            return true;
        }
        let Some(brain) = self.brains.get_mut(&slot) else {
            return false;
        };
        if ctx.level_time_ms.saturating_sub(brain.last_detour_ms) < WALL_DETOUR_INTERVAL_MS {
            return false;
        }
        brain.last_detour_ms = ctx.level_time_ms;
        let (wp, next) = {
            let Some(agent) = self.manager.agent(slot) else {
                return false;
            };
            let Some(wp) = agent.locomotion.current_waypoint() else {
                return false;
            };
            (wp, agent.locomotion.next_waypoint())
        };
        if self.segment_blocked_by_classic_breakable(obs.origin, wp.pos) {
            return false;
        }
        // A coarse polygon corner can be inside a prop. Detouring back to that
        // same corner just repeats the stall. Probe the following leg instead.
        if obs.water_level < 2
            && !obs.on_ladder
            && plain_ground(wp)
            && let Some(next) = next.filter(|p| plain_ground(*p))
            && obs.origin.distance(wp.pos) <= WALL_LOOKAHEAD
            && obs.origin.distance(next.pos) <= WALL_LOOKAHEAD * 2.0
            && !self.segment_blocked_by_classic_breakable(obs.origin, next.pos)
            && !direct_walk_clear(ctx.world, obs.origin, wp.pos)
            && direct_walk_clear(ctx.world, obs.origin, next.pos)
            && let Some(agent) = self.manager.agent_mut(slot)
        {
            agent.locomotion.skip_waypoints_while(|p| *p == wp);
            return true;
        }
        let points = match obs.water_level {
            2 if wp.area_flags & (NAV_AREA_WATER | NAV_AREA_LADDER) == 0 => {
                find_bank_exit(ctx.world, obs.origin, wp.pos).map(|exit| vec![exit])
            }
            2.. => None,
            // Several bots can stall at the same doorway on the same tick.
            // Charge recovery probes to the same budget as proactive probes.
            _ => {
                let available = self.scheduler.remaining_detour_traces();
                let mut left = available;
                let path =
                    find_wall_detour_budgeted(ctx.world, obs.origin, wp.pos, Some(&mut left));
                self.scheduler.record_detour_traces(available - left);
                path
            }
        };
        let Some(points) = points else {
            return false;
        };
        tracing::debug!(bot = slot, origin = ?obs.origin, ?points, "bot wall detour");
        if let Some(agent) = self.manager.agent_mut(slot) {
            agent.locomotion.insert_detour(&points);
        }
        true
    }

    /// Route a foot bot around a vehicle, objective or Classic `script_mover` hull blocking
    /// the way to its current waypoint. Path waypoints that fall under a hull are
    /// skipped first. `proactive` probes only hulls close ahead, before the bot has walked into
    /// one. Rate-limited per bot by [`WALL_DETOUR_INTERVAL_MS`].
    pub(super) fn try_hull_detour(
        &mut self,
        slot: usize,
        obs: &BotPlayerObservation,
        ctx: &BotWorldContext<'_>,
        proactive: bool,
        ignore_vehicle: Option<i32>,
    ) -> bool {
        /// Proactive probing only reacts to hulls whose centre is this close.
        const PROACTIVE_RADIUS: f32 = 384.0;

        if self.tick_hulls_scratch.is_empty() {
            return false;
        }
        // Hoist cooldown and active-waypoint checks before filtering any hulls.
        let Some(brain) = self.brains.get(&slot) else {
            return false;
        };
        if ctx.level_time_ms.saturating_sub(brain.last_detour_ms) < WALL_DETOUR_INTERVAL_MS {
            return false;
        }
        let (wp, riding_mover) = {
            let Some(agent) = self.manager.agent(slot) else {
                return false;
            };
            let Some(wp) = agent.locomotion.current_waypoint() else {
                return false;
            };
            (wp, agent.locomotion.traversal().ride.is_active())
        };
        let radius = if proactive {
            PROACTIVE_RADIUS
        } else {
            SEARCH_RADIUS
        };
        let radius_sq = radius * radius;
        let origin_xy = obs.origin.truncate();
        let probe_min_z = obs.origin.z + PROBE_MINS.z;
        let probe_max_z = obs.origin.z + PROBE_MAXS.z;

        self.detour_hulls_scratch.clear();
        for hull in &self.tick_hulls_scratch {
            if hull.is_classic_mover && riding_mover {
                continue;
            }
            if ignore_vehicle.is_some() && hull.vehicle_entity == ignore_vehicle {
                continue;
            }
            if hull.origin_xy.distance_squared(origin_xy) > radius_sq {
                continue;
            }
            if let Some((min_z, max_z)) = hull.obj_z_range
                && (max_z <= probe_min_z || min_z >= probe_max_z)
            {
                continue;
            }
            self.detour_hulls_scratch.push(hull.footprint);
        }
        if self.detour_hulls_scratch.is_empty() {
            return false;
        }
        if !self
            .detour_hulls_scratch
            .iter()
            .any(|h| h.blocks_segment(obs.origin, wp.pos))
        {
            return false;
        }
        let Some(brain) = self.brains.get_mut(&slot) else {
            return false;
        };
        brain.last_detour_ms = ctx.level_time_ms;
        let Some(agent) = self.manager.agent_mut(slot) else {
            return false;
        };
        let hulls = &self.detour_hulls_scratch;
        agent
            .locomotion
            .skip_waypoints_while(|wp| hulls.iter().any(|h| h.blocks_point(wp.pos)));
        let Some(points) = agent
            .locomotion
            .current_waypoint()
            .and_then(|wp| find_hull_detour(ctx.world, hulls, obs.origin, wp.pos))
        else {
            return false;
        };
        tracing::debug!(bot = slot, origin = ?obs.origin, ?points, proactive, "bot hull detour");
        agent.locomotion.insert_detour(&points);
        true
    }
}

#[cfg(test)]
mod tests;
