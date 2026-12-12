use etgold_bsp::{NAV_AREA_CROUCH, NAV_AREA_DOORWAY, NAV_AREA_LADDER, NAV_AREA_WATER, NavPolyRef};
use glam::{Vec2, Vec3};

use super::filter::NavWaypoint;

/// Area flags that trigger explicit traversal behaviour in locomotion (crouch, swim, climb, door)
/// and therefore receive portal crossing markers during funnel smoothing.
const SPECIAL_TRAVERSAL_AREAS: u32 =
    NAV_AREA_CROUCH | NAV_AREA_WATER | NAV_AREA_LADDER | NAV_AREA_DOORWAY;

#[derive(Debug, Clone, Copy)]
pub(super) enum StepTransition {
    Start,
    Portal {
        left: Vec3,
        right: Vec3,
    },
    OffMesh {
        link_idx: usize,
        entry: Vec3,
        exit: Vec3,
        area_flags: u32,
    },
}

#[derive(Debug, Clone, Copy)]
pub(super) struct CorridorStep {
    pub(super) poly: NavPolyRef,
    pub(super) area_flags: u32,
    pub(super) via: StepTransition,
}

#[derive(Debug, Clone, Copy)]
struct FunnelPortal {
    left: Vec3,
    right: Vec3,
    area_flags: u32,
    poly: NavPolyRef,
}

/// Ensures `(left, right)` are oriented consistently relative to `from -> to` in right-handed
/// Z-up XY space (`left` CCW / positive cross product relative to travel direction).
#[inline]
pub(super) fn orient_portal_for_travel(
    from: Vec3,
    to: Vec3,
    left: Vec3,
    right: Vec3,
) -> (Vec3, Vec3) {
    let dir = Vec2::new(to.x - from.x, to.y - from.y);
    let to_left = Vec2::new(left.x - from.x, left.y - from.y);
    let to_right = Vec2::new(right.x - from.x, right.y - from.y);
    let cross_left = dir.x * to_left.y - dir.y * to_left.x;
    let cross_right = dir.x * to_right.y - dir.y * to_right.x;
    if cross_left < cross_right {
        (right, left)
    } else {
        (left, right)
    }
}

/// Double signed triangle area in XY (`> 0` when `c` is CCW / left of `a -> b`).
#[inline]
fn tri_area_2d(a: Vec3, b: Vec3, c: Vec3) -> f32 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

#[inline]
fn xy_near(a: Vec3, b: Vec3) -> bool {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    dx * dx + dy * dy <= 1e-4
}

/// Runs the Simple Stupid Funnel Algorithm across contiguous portal runs while preserving exact
/// off-mesh link entry/exit waypoints and special-area transitions.
pub(super) fn smooth_corridor_with_funnel(
    steps: &[CorridorStep],
    start_pos: Vec3,
    end_pos: Vec3,
) -> Vec<NavWaypoint> {
    if steps.is_empty() {
        return Vec::new();
    }

    let mut out: Vec<NavWaypoint> = Vec::new();
    let mut run_start = start_pos;
    let mut run_start_poly = steps[0].poly;
    let mut run_start_area = steps[0].area_flags;
    let mut portals: Vec<FunnelPortal> = Vec::new();

    for step in steps.iter().skip(1) {
        match step.via {
            StepTransition::Start => {}
            StepTransition::Portal { left, right } => {
                portals.push(FunnelPortal {
                    left,
                    right,
                    area_flags: step.area_flags,
                    poly: step.poly,
                });
            }
            StepTransition::OffMesh {
                link_idx,
                entry,
                exit,
                area_flags,
            } => {
                let entry_poly = portals.last().map_or(run_start_poly, |p| p.poly);
                // Smooth the portal run leading up to the off-mesh entry point.
                let segment = funnel_string_pull(
                    run_start,
                    run_start_poly,
                    run_start_area,
                    entry,
                    entry_poly,
                    area_flags,
                    &portals,
                );
                append_waypoints(&mut out, &segment);
                // Tag the off-mesh entry and exit explicitly for locomotion (ladder/drop/door).
                push_waypoint_dedup(
                    &mut out,
                    NavWaypoint {
                        pos: entry,
                        area_flags,
                        poly: Some(entry_poly),
                        offmesh_link: Some(link_idx),
                        is_offmesh_exit: false,
                    },
                );
                push_waypoint_dedup(
                    &mut out,
                    NavWaypoint {
                        pos: exit,
                        // After touching the lip we steer at the far end of the ladder.
                        // The landing polygon itself is usually ordinary ground.
                        area_flags: step.area_flags | (area_flags & NAV_AREA_LADDER),
                        poly: Some(step.poly),
                        offmesh_link: Some(link_idx),
                        is_offmesh_exit: true,
                    },
                );
                portals.clear();
                run_start = exit;
                run_start_poly = step.poly;
                run_start_area = step.area_flags;
            }
        }
    }

    let last = steps[steps.len() - 1];
    let tail = funnel_string_pull(
        run_start,
        run_start_poly,
        run_start_area,
        end_pos,
        last.poly,
        last.area_flags,
        &portals,
    );
    append_waypoints(&mut out, &tail);
    out
}

fn push_waypoint_dedup(out: &mut Vec<NavWaypoint>, wp: NavWaypoint) {
    if let Some(prev) = out.last_mut()
        && prev.pos.distance_squared(wp.pos) <= 1.0
    {
        if wp.offmesh_link.is_some() {
            *prev = wp;
        } else {
            prev.area_flags |= wp.area_flags & SPECIAL_TRAVERSAL_AREAS;
        }
        return;
    }
    out.push(wp);
}

fn append_waypoints(out: &mut Vec<NavWaypoint>, slice: &[NavWaypoint]) {
    for &wp in slice {
        push_waypoint_dedup(out, wp);
    }
}

/// Classic Simple Stupid Funnel Algorithm (SSFA) in right-handed Z-up XY space with Z
/// interpolation across special-area portal crossings.
fn funnel_string_pull(
    start: Vec3,
    start_poly: NavPolyRef,
    start_area: u32,
    end: Vec3,
    end_poly: NavPolyRef,
    end_area: u32,
    portals: &[FunnelPortal],
) -> Vec<NavWaypoint> {
    let mut full_portals: Vec<FunnelPortal> = Vec::with_capacity(portals.len() + 2);
    full_portals.push(FunnelPortal {
        left: start,
        right: start,
        area_flags: start_area,
        poly: start_poly,
    });
    full_portals.extend_from_slice(portals);
    full_portals.push(FunnelPortal {
        left: end,
        right: end,
        area_flags: end_area,
        poly: end_poly,
    });

    let mut raw_corners: Vec<(Vec3, usize, u32, NavPolyRef)> = Vec::new();
    raw_corners.push((start, 0, start_area, start_poly));

    let mut portal_apex = start;
    let mut portal_left = start;
    let mut portal_right = start;
    let mut left_index = 0usize;
    let mut right_index = 0usize;

    let mut i = 1usize;
    while i < full_portals.len() {
        let left = full_portals[i].left;
        let right = full_portals[i].right;

        // Right vertex update: in right-handed Z-up XY, `tri_area_2d(apex, portal_right, right) >=
        // 0` means `right` moves CCW (inward toward the funnel).
        if tri_area_2d(portal_apex, portal_right, right) >= 0.0 {
            if xy_near(portal_apex, portal_right)
                || tri_area_2d(portal_apex, portal_left, right) < 0.0
            {
                portal_right = right;
                right_index = i;
            } else {
                // Right crossed over left: emit left corner and restart funnel from left_index.
                let corner_meta = full_portals[left_index];
                raw_corners.push((
                    portal_left,
                    left_index,
                    corner_meta.area_flags,
                    corner_meta.poly,
                ));
                portal_apex = portal_left;
                let apex_index = left_index;
                portal_left = portal_apex;
                portal_right = portal_apex;
                left_index = apex_index;
                right_index = apex_index;
                i = apex_index + 1;
                continue;
            }
        }

        // Left vertex update: `tri_area_2d(apex, portal_left, left) <= 0` means `left` moves CW
        // (inward toward the funnel).
        if tri_area_2d(portal_apex, portal_left, left) <= 0.0 {
            if xy_near(portal_apex, portal_left)
                || tri_area_2d(portal_apex, portal_right, left) > 0.0
            {
                portal_left = left;
                left_index = i;
            } else {
                // Left crossed over right: emit right corner and restart funnel from right_index.
                let corner_meta = full_portals[right_index];
                raw_corners.push((
                    portal_right,
                    right_index,
                    corner_meta.area_flags,
                    corner_meta.poly,
                ));
                portal_apex = portal_right;
                let apex_index = right_index;
                portal_left = portal_apex;
                portal_right = portal_apex;
                left_index = apex_index;
                right_index = apex_index;
                i = apex_index + 1;
                continue;
            }
        }

        i += 1;
    }

    let last_idx = full_portals.len() - 1;
    raw_corners.push((end, last_idx, end_area, end_poly));

    // Inject special-area portal crossings (crouch, water, ladder, doorway) with interpolated Z so
    // locomotion receives exact posture/medium transition points without losing funnel tightness.
    let mut out: Vec<NavWaypoint> = Vec::with_capacity(raw_corners.len());
    for win in raw_corners.windows(2) {
        let (p0, idx0, area0, poly0) = win[0];
        let (p1, idx1, area1, poly1) = win[1];
        push_waypoint_dedup(
            &mut out,
            NavWaypoint {
                pos: p0,
                area_flags: area0,
                poly: Some(poly0),
                offmesh_link: None,
                is_offmesh_exit: false,
            },
        );
        let mut active_special = area0 & SPECIAL_TRAVERSAL_AREAS;
        for portal in full_portals.iter().take(idx1).skip(idx0 + 1) {
            let portal_special = portal.area_flags & SPECIAL_TRAVERSAL_AREAS;
            if portal_special != active_special {
                let crossing = segment_portal_crossing(p0, p1, portal.left, portal.right);
                push_waypoint_dedup(
                    &mut out,
                    NavWaypoint {
                        pos: crossing,
                        area_flags: portal.area_flags,
                        poly: Some(portal.poly),
                        offmesh_link: None,
                        is_offmesh_exit: false,
                    },
                );
                active_special = portal_special;
            }
        }
        push_waypoint_dedup(
            &mut out,
            NavWaypoint {
                pos: p1,
                area_flags: area1,
                poly: Some(poly1),
                offmesh_link: None,
                is_offmesh_exit: false,
            },
        );
    }

    out
}

/// Computes the crossing point in 3D where travel segment `seg_a -> seg_b` intersects portal edge
/// `portal_left -> portal_right` in XY, interpolating Z along the portal segment.
fn segment_portal_crossing(
    seg_a: Vec3,
    seg_b: Vec3,
    portal_left: Vec3,
    portal_right: Vec3,
) -> Vec3 {
    let r = Vec2::new(seg_b.x - seg_a.x, seg_b.y - seg_a.y);
    let s = Vec2::new(
        portal_right.x - portal_left.x,
        portal_right.y - portal_left.y,
    );
    let denom = r.x * s.y - r.y * s.x;
    if denom.abs() > 1e-5 {
        let qp = Vec2::new(portal_left.x - seg_a.x, portal_left.y - seg_a.y);
        let u = (qp.x * r.y - qp.y * r.x) / denom;
        let u_clamped = u.clamp(0.0, 1.0);
        return portal_left.lerp(portal_right, u_clamped);
    }
    portal_left.lerp(portal_right, 0.5)
}
