//! Mover riding and tag attachment (`CG_AdjustPositionForMover`, `CG_AttachBitsToTank`,
//! `CG_PositionEntityOnTag`).

use super::*;

/// Carry a point riding `mover` from `from_time` to `to_time` (`CG_AdjustPositionForMover`).
///
/// Returns the adjusted point and the mover's angular delta (degrees). `pivot` is the point the
/// reference rotates around (`cg.snap->ps.origin`); the mover's own reference origin is its
/// trajectory evaluated at `to_time`, following `splines` for `TR_SPLINE` / `TR_LINEAR_PATH`
/// movers (`effect2Time`). Path-linked train cars (`EF_PATH_LINK`) need their parents: use
/// [`adjust_position_for_mover_num`].
#[cfg(test)]
#[must_use]
pub fn adjust_position_for_mover(
    input: Vec3,
    mover: &EntityState,
    from_time: i32,
    to_time: i32,
    pivot: Vec3,
    splines: &SplinePaths,
) -> (Vec3, Vec3) {
    adjust_position_for_mover_sub_ms(input, mover, from_time, to_time, 0.0, pivot, splines)
}

fn adjust_position_for_mover_sub_ms(
    input: Vec3,
    mover: &EntityState,
    from_time: i32,
    to_time: i32,
    to_sub_ms: f32,
    pivot: Vec3,
    splines: &SplinePaths,
) -> (Vec3, Vec3) {
    let old = (
        entity_origin_at(mover, from_time, splines),
        entity_angles_at(mover, from_time, splines),
    );
    let new = (
        entity_origin_at_sub_ms(mover, to_time, to_sub_ms, splines),
        entity_angles_at_sub_ms(mover, to_time, to_sub_ms, splines),
    );
    carry_with_mover(input, old, new, pivot)
}

/// `CG_AdjustPositionForMover` once the mover's `(origin, angles)` at both times are known.
///
/// Wraps angular deltas along the shortest circular arc so crossing the `0° / 360°` seam never
/// introduces a ±360° jump, and composes the full 3D orientation delta (`new_axis * old_axis^T`)
/// so pitched / rolled vehicles carry riders without rotational slip.
fn carry_with_mover(
    input: Vec3,
    (old_origin, old_angles): (Vec3, Vec3),
    (origin, angles): (Vec3, Vec3),
    pivot: Vec3,
) -> (Vec3, Vec3) {
    let delta_angles = Vec3::new(
        shortest_angle_delta(old_angles.x, angles.x),
        shortest_angle_delta(old_angles.y, angles.y),
        shortest_angle_delta(old_angles.z, angles.z),
    );
    if delta_angles == Vec3::ZERO {
        return (input + (origin - old_origin), Vec3::ZERO);
    }

    let old_axis = angles_to_axis(old_angles);
    let new_axis = angles_to_axis(angles);
    let local = old_axis.transpose() * (pivot - old_origin);
    let rotated = origin + new_axis * local;
    (input + (rotated - pivot), delta_angles)
}

/// [`carry_with_mover`] pivoting directly on `input` (the rider's actual point on the mover).
#[inline]
#[must_use]
pub(crate) fn carry_point_with_mover(
    input: Vec3,
    old_pose: (Vec3, Vec3),
    new_pose: (Vec3, Vec3),
) -> (Vec3, Vec3) {
    carry_with_mover(input, old_pose, new_pose, input)
}

/// `adjust_position_for_mover` looking `mover_num` up in `entities`; non-movers and
/// out-of-range numbers leave `input` unchanged (`CG_AdjustPositionForMover` guards).
#[must_use]
pub fn adjust_position_for_mover_num(
    input: Vec3,
    mover_num: i32,
    entities: &[EntityState],
    from_time: i32,
    to_time: i32,
    pivot: Vec3,
    splines: &SplinePaths,
) -> (Vec3, Vec3) {
    adjust_position_for_mover_num_sorted(
        input, mover_num, entities, false, from_time, to_time, 0.0, pivot, splines,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn adjust_position_for_mover_num_sorted(
    input: Vec3,
    mover_num: i32,
    entities: &[EntityState],
    sorted: bool,
    from_time: i32,
    to_time: i32,
    to_sub_ms: f32,
    pivot: Vec3,
    splines: &SplinePaths,
) -> (Vec3, Vec3) {
    if mover_num <= 0 || mover_num >= ENTITYNUM_MAX_NORMAL {
        return (input, Vec3::ZERO);
    }
    match find_entity_sorted(entities, mover_num, sorted).filter(|e| e.e_type == ET_MOVER) {
        // `CG_AddLinkedEntity(cent, qtrue, fromTime / toTime)` for train cars.
        Some(mover) if mover.e_flags & EF_PATH_LINK != 0 => carry_with_mover(
            input,
            entity_transform_at_sorted(mover, from_time, 0.0, entities, sorted, splines),
            entity_transform_at_sorted(mover, to_time, to_sub_ms, entities, sorted, splines),
            pivot,
        ),
        Some(mover) => adjust_position_for_mover_sub_ms(
            input, mover, from_time, to_time, to_sub_ms, pivot, splines,
        ),
        None => (input, Vec3::ZERO),
    }
}

/// Entity `number` in a snapshot's entity list.
///
/// When `sorted` is `true`, `entities` is already known to be sorted by ascending `number`, so
/// a binary-search miss returns `None` immediately without a linear fallback scan.
pub(super) fn find_entity_sorted(
    entities: &[EntityState],
    number: i32,
    sorted: bool,
) -> Option<&EntityState> {
    match entities.binary_search_by_key(&number, |e| e.number) {
        Ok(idx) => Some(&entities[idx]),
        Err(_) if sorted => None,
        // Network snapshots are always sorted by ascending `number`; fall back to a linear
        // lookup only if a synthetic caller passed an unsorted slice.
        Err(_) => entities.iter().find(|e| e.number == number),
    }
}

/// `(origin, angles)` of `ent` at `at_time_ms`: its `pos` / `apos` trajectories, or for a
/// path-linked train car (`EF_PATH_LINK`) its place behind its parents in `entities`
/// ([`SplinePaths::linked_entity_transform`], falling back to the trajectories when the chain
/// cannot be resolved).
#[must_use]
pub fn entity_transform_at(
    ent: &EntityState,
    at_time_ms: i32,
    entities: &[EntityState],
    splines: &SplinePaths,
) -> (Vec3, Vec3) {
    entity_transform_at_sorted(ent, at_time_ms, 0.0, entities, false, splines)
}

fn entity_transform_at_sorted(
    ent: &EntityState,
    at_time_ms: i32,
    sub_ms: f32,
    entities: &[EntityState],
    sorted: bool,
    splines: &SplinePaths,
) -> (Vec3, Vec3) {
    splines
        .linked_entity_transform_sub_ms(ent, at_time_ms, sub_ms, |n| {
            find_entity_sorted(entities, n, sorted)
        })
        .unwrap_or_else(|| {
            (
                entity_origin_at_sub_ms(ent, at_time_ms, sub_ms, splines),
                entity_angles_at_sub_ms(ent, at_time_ms, sub_ms, splines),
            )
        })
}

/// `AnglesToAxis`: `[forward, left, up]` columns for `[pitch, yaw, roll]` degrees.
#[must_use]
pub fn angles_to_axis(angles_deg: Vec3) -> Mat3 {
    let (forward, right, up) = angle_vectors(angles_deg);
    Mat3::from_cols(forward, -right, up)
}

/// `AxisToAngles`: `[pitch, yaw, roll]` degrees of an orthonormal `[forward, left, up]` basis
/// (the inverse of [`angles_to_axis`]).
#[must_use]
pub fn axis_to_angles(axis: Mat3) -> Vec3 {
    let forward = axis.x_axis;
    let pitch = (-forward.z).atan2(forward.x.hypot(forward.y)).to_degrees();
    let (yaw, roll) = if forward.x.hypot(forward.y) > 1e-6 {
        (
            forward.y.atan2(forward.x).to_degrees(),
            axis.y_axis.z.atan2(axis.z_axis.z).to_degrees(),
        )
    } else {
        // Looking straight up / down: fold the roll into the yaw.
        ((-axis.y_axis.x).atan2(axis.y_axis.y).to_degrees(), 0.0)
    };
    Vec3::new(pitch, yaw, roll)
}

/// `CG_AddEntityToTag` / `CG_PositionEntityOnTag`: the world pose of an entity riding a tag of
/// its parent.
///
/// `parent_origin` / `parent_axis` are the parent's render pose (`refEnt.origin` / `axis`);
/// `tag` is the parent model's tag (`trap_R_LerpTag`: origin and `[forward, left, up]` axis in
/// model space; pass `None` for a missing tag, which sits on the parent origin with its axis).
/// Non-player children (`is_player == false`) turn with the tag: their own `angles` rotate
/// about the tag axis unless `face_own_angles` (`entityState.density != 0`), when they keep
/// their own world angles. Returns `(origin, angles)`.
#[must_use]
pub fn attach_to_tag(
    parent_origin: Vec3,
    parent_axis: Mat3,
    tag: Option<(Vec3, Mat3)>,
    angles: Vec3,
    face_own_angles: bool,
    is_player: bool,
) -> (Vec3, Vec3) {
    let (tag_origin, tag_axis) = tag.unwrap_or((Vec3::ZERO, Mat3::IDENTITY));
    let origin = parent_origin + parent_axis * tag_origin;
    if is_player || face_own_angles {
        return (origin, angles);
    }
    let world_tag_axis = parent_axis * tag_axis;
    (
        origin,
        axis_to_angles(world_tag_axis * angles_to_axis(angles)),
    )
}
