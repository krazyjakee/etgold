//! Disembark placement for vehicle crew (#87).
//!
//! Exit spots are validated against the world **and** the vehicle's own oriented hull (which the
//! caller usually passes through `pass_entity_num`, so world traces alone would happily accept a
//! spot inside it), dropped to the ground with the standing player box, and checked for a clear
//! line from the seat so crew never pop through thin walls.

use glam::Vec3;

use super::oriented_box::OrientedBox;
use super::{
    DynamicVehicleSpec, VehicleMoveState, vehicle_local_to_world, vehicle_seat_world_transform,
    vehicle_seat_world_transform_with_spec,
};
use crate::clipmap::{TraceResult, angle_vectors};
use crate::collision_world::CollisionWorld;
use crate::contents::{CONTENTS_SOLID, MASK_PLAYERSOLID};
use crate::wet_move::{STAND_MAXS, STAND_MINS};

/// Gap kept between the hull and the standing player box on the first exit ring.
const EXIT_GAP: f32 = 12.0;

/// Extra distance of each further exit ring.
const EXIT_RING_STEP: f32 = 48.0;

/// Number of exit rings tried around the hull.
const EXIT_RINGS: usize = 3;

/// Heights (feet above the hull's ground plane) a candidate is first tested at before dropping.
const EXIT_RAISE_HEIGHTS: [f32; 3] = [48.0, 20.0, 4.0];

/// How far below the raised test point an exit spot may drop to find the ground.
const EXIT_DROP_DIST: f32 = 192.0;

/// Clearance kept above the hull top for roof spots.
const ROOF_GAP: f32 = 2.0;

/// Inflation of the vehicle hull for exit validation (keeps crew from spawning flush against it).
const HULL_EXIT_MARGIN: f32 = 1.0;

/// Find a safe, non-solid Z-up standing origin when a player exits `seat_index`.
///
/// Tries the seat's preferred exit offset, its mirror, then rings of side / rear / front /
/// corner spots at increasing distance, and finally the roof. Every candidate is tested with the
/// standing player box (`STAND_MINS..STAND_MAXS`) against `world` (skipping
/// `pass_entity_num`) and against the vehicle's own oriented hull, dropped onto the ground (or
/// the hull roof), re-verified, and must have a clear line from the seat.
#[must_use]
pub fn find_clear_exit_origin(
    state: &VehicleMoveState,
    seat_index: u8,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) -> Option<Vec3> {
    let spec = state.spec();
    let seat = spec.seats.get(usize::from(seat_index))?;
    let seat_origin = vehicle_seat_world_transform(state, seat_index)
        .map(|pose| pose.origin)
        .filter(|p| p.is_finite());
    find_clear_exit_origin_inner(
        state,
        spec.hull_mins,
        spec.hull_maxs,
        seat.local_offset,
        seat.exit_local_offset,
        seat_origin,
        world,
        pass_entity_num,
    )
}

/// Find a safe, non-solid Z-up standing origin when a player exits `seat_index` on any
/// data-driven [`DynamicVehicleSpec`].
#[must_use]
pub fn find_clear_exit_origin_with_spec(
    state: &VehicleMoveState,
    spec: &DynamicVehicleSpec,
    seat_index: u8,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) -> Option<Vec3> {
    let seat = spec.seats.get(usize::from(seat_index))?;
    let seat_origin = vehicle_seat_world_transform_with_spec(state, spec, seat_index)
        .map(|pose| pose.origin)
        .filter(|p| p.is_finite());
    find_clear_exit_origin_inner(
        state,
        spec.hull_mins,
        spec.hull_maxs,
        seat.local_offset,
        seat.exit_local_offset,
        seat_origin,
        world,
        pass_entity_num,
    )
}

#[allow(clippy::too_many_arguments)]
fn find_clear_exit_origin_inner(
    state: &VehicleMoveState,
    hull_mins: Vec3,
    hull_maxs: Vec3,
    seat_local_offset: Vec3,
    seat_exit_local_offset: Vec3,
    seat_world_origin: Option<Vec3>,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) -> Option<Vec3> {
    if !(state.origin.is_finite() && state.hull_angles.is_finite()) {
        return None;
    }
    let hull = ExitHull::new(state, hull_mins, hull_maxs)?;
    let seat_origin = seat_world_origin.unwrap_or(hull.obb.center);

    let (yaw_fwd, yaw_right, _) = angle_vectors(Vec3::new(0.0, state.hull_angles.y, 0.0));
    let yaw_left = -yaw_right;
    let side_sign = if seat_exit_local_offset.y < 0.0 {
        -1.0
    } else {
        1.0
    };
    let half_width = hull_mins.y.abs().max(hull_maxs.y.abs());
    let player_half = STAND_MAXS.x.max(STAND_MAXS.y);
    let preferred = [
        (seat_exit_local_offset.x, seat_exit_local_offset.y),
        (seat_exit_local_offset.x, -seat_exit_local_offset.y),
    ];

    let mut candidates: Vec<(f32, f32)> = Vec::with_capacity(2 + EXIT_RINGS * 14);
    candidates.extend(preferred);
    for ring in 0..EXIT_RINGS {
        let out = player_half + EXIT_GAP + EXIT_RING_STEP * ring as f32;
        let side = half_width + out;
        let front = hull_maxs.x + out;
        let rear = hull_mins.x - out;
        let fwd_x = hull_maxs.x * 0.6;
        let back_x = hull_mins.x * 0.6;
        for sign in [side_sign, -side_sign] {
            candidates.extend([
                (0.0, sign * side),
                (back_x, sign * side),
                (fwd_x, sign * side),
            ]);
        }
        candidates.extend([
            (rear, 0.0),
            (rear, side_sign * half_width * 0.6),
            (rear, -side_sign * half_width * 0.6),
            (front, 0.0),
            (front, side_sign * half_width * 0.6),
            (front, -side_sign * half_width * 0.6),
            (rear, side_sign * side),
            (rear, -side_sign * side),
        ]);
    }

    // Candidate heights follow the hull's (tilted) wheel plane, which approximates the slope the
    // vehicle stands on.
    let hull_up = hull.obb.axes[2];
    let up_z = hull_up.z.max(0.2);
    for (x, y) in candidates {
        let ground = state.origin + yaw_fwd * x + yaw_left * y;
        let plane_z = state.origin.z
            - (hull_up.x * (ground.x - state.origin.x) + hull_up.y * (ground.y - state.origin.y))
                / up_z;
        for raise in EXIT_RAISE_HEIGHTS {
            let raised = Vec3::new(ground.x, ground.y, plane_z + raise - STAND_MINS.z);
            if let Some(spot) = try_exit_spot(raised, seat_origin, &hull, world, pass_entity_num) {
                return Some(spot);
            }
        }
    }

    // Last validated resort: stand on the hull roof.
    let seat_x = seat_local_offset
        .x
        .clamp(hull_mins.x * 0.6, hull_maxs.x * 0.6);
    for x in [seat_x, 0.0, hull_mins.x * 0.6, hull_maxs.x * 0.6] {
        let roof = roof_point(state, hull_maxs.z, x);
        if let Some(spot) = try_exit_spot(roof, seat_origin, &hull, world, pass_entity_num) {
            return Some(spot);
        }
    }
    None
}

/// Unvalidated last-resort exit origin standing on the hull roof above `seat_index` (never
/// inside the hull). Use only when [`find_clear_exit_origin`] found nothing.
#[must_use]
pub fn vehicle_roof_exit_origin(state: &VehicleMoveState, seat_index: u8) -> Vec3 {
    let spec = state.spec();
    let seat_x = spec
        .seats
        .get(usize::from(seat_index))
        .map_or(0.0, |seat| seat.local_offset.x);
    roof_exit_origin_inner(state, spec.hull_mins, spec.hull_maxs, seat_x)
}

/// Unvalidated last-resort roof exit origin for any data-driven [`DynamicVehicleSpec`].
#[must_use]
pub fn vehicle_roof_exit_origin_with_spec(
    state: &VehicleMoveState,
    spec: &DynamicVehicleSpec,
    seat_index: u8,
) -> Vec3 {
    let seat_x = spec
        .seats
        .get(usize::from(seat_index))
        .map_or(0.0, |seat| seat.local_offset.x);
    roof_exit_origin_inner(state, spec.hull_mins, spec.hull_maxs, seat_x)
}

fn roof_exit_origin_inner(
    state: &VehicleMoveState,
    hull_mins: Vec3,
    hull_maxs: Vec3,
    seat_local_x: f32,
) -> Vec3 {
    let seat_x = seat_local_x.clamp(hull_mins.x * 0.6, hull_maxs.x * 0.6);
    let roof = roof_point(state, hull_maxs.z, seat_x);
    if roof.is_finite() {
        roof
    } else {
        state.origin + Vec3::new(0.0, 0.0, hull_maxs.z - STAND_MINS.z + ROOF_GAP)
    }
}

/// Standing origin just above the (possibly tilted) hull roof at local `x`.
fn roof_point(state: &VehicleMoveState, hull_max_z: f32, x: f32) -> Vec3 {
    let (_, _, up) = angle_vectors(state.hull_angles);
    let up_z = up.z.max(0.2);
    let top = vehicle_local_to_world(
        state.origin,
        state.hull_angles,
        Vec3::new(x, 0.0, hull_max_z),
    );
    // The axial player box must clear the tilted roof across its whole footprint.
    let tilt_rise = STAND_MAXS.x * (up.x.abs() + up.y.abs()) / up_z;
    Vec3::new(top.x, top.y, top.z - STAND_MINS.z + ROOF_GAP + tilt_rise)
}

/// The vehicle's own hull as seen by exit validation.
struct ExitHull {
    obb: OrientedBox,
}

impl ExitHull {
    fn new(state: &VehicleMoveState, hull_mins: Vec3, hull_maxs: Vec3) -> Option<Self> {
        let mins = hull_mins - Vec3::splat(HULL_EXIT_MARGIN);
        let maxs = hull_maxs + Vec3::splat(HULL_EXIT_MARGIN);
        let obb = OrientedBox::new(state.origin, state.hull_angles, mins, maxs)?;
        Some(Self { obb })
    }

    fn trace(&self, start: Vec3, end: Vec3) -> TraceResult {
        self.obb
            .trace(start, end, STAND_MINS, STAND_MAXS, CONTENTS_SOLID, false)
    }
}

/// Standing-box trace against `world` and the vehicle's own hull, keeping the nearer hit.
fn trace_with_hull(
    start: Vec3,
    end: Vec3,
    hull: &ExitHull,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) -> TraceResult {
    let world_tr = world.trace_world_and_entities(
        start,
        end,
        STAND_MINS,
        STAND_MAXS,
        pass_entity_num,
        MASK_PLAYERSOLID,
        false,
    );
    let hull_tr = hull.trace(start, end);
    let mut best = if hull_tr.fraction < world_tr.fraction {
        hull_tr
    } else {
        world_tr
    };
    best.start_solid = world_tr.start_solid || hull_tr.start_solid;
    best.all_solid = world_tr.all_solid || hull_tr.all_solid;
    best
}

/// Validate one raised candidate: clear, dropped to the ground, still clear, and reachable from
/// the seat without crossing world geometry.
fn try_exit_spot(
    raised: Vec3,
    seat_origin: Vec3,
    hull: &ExitHull,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) -> Option<Vec3> {
    if !raised.is_finite() {
        return None;
    }
    let check = trace_with_hull(raised, raised, hull, world, pass_entity_num);
    if check.start_solid || check.all_solid {
        return None;
    }
    let drop = trace_with_hull(
        raised,
        raised - Vec3::new(0.0, 0.0, EXIT_DROP_DIST),
        hull,
        world,
        pass_entity_num,
    );
    if drop.start_solid || drop.all_solid {
        return None;
    }
    let landed = if drop.fraction < 1.0 {
        drop.end_pos
    } else {
        raised
    };
    let verify = trace_with_hull(landed, landed, hull, world, pass_entity_num);
    if verify.start_solid || verify.all_solid {
        return None;
    }
    // A clear line from the seat keeps crew from exiting through walls the hull is pressed on.
    let sight = world.trace_world_and_entities(
        seat_origin,
        landed,
        Vec3::ZERO,
        Vec3::ZERO,
        pass_entity_num,
        MASK_PLAYERSOLID,
        false,
    );
    if sight.fraction < 1.0 && !sight.start_solid {
        return None;
    }
    Some(landed)
}
