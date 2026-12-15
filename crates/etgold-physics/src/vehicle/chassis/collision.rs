//! Compound chassis collision volumes, sweep queries, slide-clipping, and step-up.

use glam::Vec3;

use super::super::VehicleMoveState;
use super::{ChassisSpecRef, HullFrame};
use crate::collision_world::CollisionWorld;
use crate::contents::MASK_PLAYERSOLID;
use crate::slide::pm_clip_velocity;

/// Upper bound on chassis collision boxes (two columns of rows).
const MAX_CHASSIS_BOXES: usize = 12;

/// Chassis boxes keep at least this much clearance over the wheel plane when the hull tilts.
const CHASSIS_BOTTOM_MARGIN: f32 = 6.0;

/// Minimum chassis box half height.
const MIN_CHASSIS_BOX_HALF_HEIGHT: f32 = 4.0;

/// Slide-move clip iterations per sub-step.
const MAX_SLIDE_BUMPS: usize = 4;

/// Contact normals with `z` below this count as walls (eligible for step-up).
pub(super) const WALL_NORMAL_Z: f32 = 0.7;

/// id Tech 3 slide overclip (`OVERCLIP`).
const VEHICLE_OVERCLIP: f32 = 1.001;

/// One world-axial chassis collision box.
#[derive(Debug, Clone, Copy, Default)]
struct ChassisBox {
    center: Vec3,
    half: Vec3,
}

/// Compound chassis collision volume at one pose.
#[derive(Debug, Clone, Copy)]
pub(super) struct ChassisShape {
    boxes: [ChassisBox; MAX_CHASSIS_BOXES],
    count: usize,
}

impl ChassisShape {
    pub(super) fn translate_z(&mut self, dz: f32) {
        for b in &mut self.boxes[..self.count] {
            b.center.z += dz;
        }
    }
}

/// Nearest blocking hit of a compound chassis sweep.
#[derive(Debug, Clone, Copy)]
pub(super) struct ChassisHit {
    pub(super) fraction: f32,
    pub(super) normal: Vec3,
}

/// Build the compound chassis volume: two columns of world-axial squares along the hull
/// footprint (placed by hull yaw), spanning from the tilted clearance plane to the deck (or the
/// superstructure top over the turret).
pub(super) fn chassis_shape_from_frames(
    spec: &ChassisSpecRef<'_>,
    origin: Vec3,
    frame: &HullFrame,
    yaw_frame: &HullFrame,
) -> ChassisShape {
    let mut shape = ChassisShape {
        boxes: [ChassisBox::default(); MAX_CHASSIS_BOXES],
        count: 0,
    };
    let up = frame.up;
    let up_z = up.z.max(0.2);

    let length = (spec.hull_maxs.x - spec.hull_mins.x).max(16.0);
    let width = (spec.hull_maxs.y - spec.hull_mins.y).max(16.0);
    let half = (width * 0.25).max(8.0);
    let columns = [spec.hull_mins.y + half, spec.hull_maxs.y - half];
    let span = (length - 2.0 * half).max(0.0);
    let rows = ((span / (2.0 * half)).ceil() as usize + 1).clamp(2, MAX_CHASSIS_BOXES / 2);
    let row_step = span / (rows - 1) as f32;

    let clearance = spec.ground_clearance.max(0.0);
    let deck = spec
        .deck_height
        .max(clearance + 2.0 * MIN_CHASSIS_BOX_HALF_HEIGHT);
    let top_full = spec.hull_maxs.z.max(deck);
    // Height change of the tilted planes across one box footprint, and how much of it the
    // clearance cannot absorb.
    let tilt_rise = half * (up.x.abs() + up.y.abs()) / up_z;
    let bottom_raise = (tilt_rise - (clearance - CHASSIS_BOTTOM_MARGIN).max(0.0)).max(0.0);
    let plane_base = up.dot(origin);

    for row in 0..rows {
        let cx = spec.hull_mins.x + half + row_step * row as f32;
        let over_superstructure = spec.superstructure_half_length > 0.0
            && (cx - spec.turret_pivot_local.x).abs() <= spec.superstructure_half_length;
        let top_local = if over_superstructure { top_full } else { deck };
        for cy in columns {
            if shape.count >= MAX_CHASSIS_BOXES {
                break;
            }
            let xy = origin + yaw_frame.fwd * cx + yaw_frame.left * cy;
            let plane_z = |local_z: f32| (plane_base + local_z - up.x * xy.x - up.y * xy.y) / up_z;
            let bottom = plane_z(clearance) + bottom_raise;
            let top = plane_z(top_local).max(bottom + 2.0 * MIN_CHASSIS_BOX_HALF_HEIGHT);
            shape.boxes[shape.count] = ChassisBox {
                center: Vec3::new(xy.x, xy.y, (top + bottom) * 0.5),
                half: Vec3::new(half, half, (top - bottom) * 0.5),
            };
            shape.count += 1;
        }
    }
    shape
}

/// For a chassis box whose sweep is `all_solid`, distinguish driving deeper into a blocking face
/// from escaping out of it (or sliding parallel to a wall / resting on flat ground).
///
/// Returns a zero-fraction hit with the blocking plane normal when horizontal motion along `disp`
/// stays embedded while the opposite direction clears into free space and `disp` pushes into that
/// face.
fn embedded_hit(
    start: Vec3,
    half: Vec3,
    disp: Vec3,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) -> Option<ChassisHit> {
    let horiz = Vec3::new(disp.x, disp.y, 0.0);
    let horiz_len_sq = horiz.length_squared();
    if horiz_len_sq <= 1e-8 {
        return None;
    }
    let hdir = horiz / horiz_len_sq.sqrt();
    let probe = half.x.max(half.y);
    let fwd = world.trace_world_and_entities(
        start,
        start + hdir * probe,
        -half,
        half,
        pass_entity_num,
        MASK_PLAYERSOLID,
        false,
    );
    if !fwd.all_solid {
        return None;
    }
    let back_in = world.trace_world_and_entities(
        start - hdir * probe,
        start,
        -half,
        half,
        pass_entity_num,
        MASK_PLAYERSOLID,
        false,
    );
    if back_in.start_solid || back_in.fraction >= 1.0 {
        return None;
    }
    let normal = back_in.plane_normal;
    let dot = disp.dot(normal);
    if !dot.is_finite() || dot >= 0.0 {
        return None;
    }
    Some(ChassisHit {
        fraction: 0.0,
        normal,
    })
}

/// Sweep every chassis box (shifted by `offset`) by `disp`; returns the nearest blocking hit.
/// Boxes already fully embedded (`all_solid`) allow escaping motion so a wedged hull can drive
/// out, while still blocking motion that drives deeper into a solid face.
pub(super) fn sweep_chassis(
    shape: &ChassisShape,
    offset: Vec3,
    disp: Vec3,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) -> Option<ChassisHit> {
    let mut best: Option<ChassisHit> = None;
    let mut best_frac = 1.0_f32;
    let mut active_disp = disp;
    for b in &shape.boxes[..shape.count] {
        let start = b.center + offset;
        let tr = world.trace_world_and_entities(
            start,
            start + active_disp,
            -b.half,
            b.half,
            pass_entity_num,
            MASK_PLAYERSOLID,
            false,
        );
        if tr.all_solid {
            if let Some(hit) = embedded_hit(start, b.half, disp, world, pass_entity_num) {
                return Some(hit);
            }
            continue;
        }
        if tr.fraction >= 1.0 {
            continue;
        }
        let full_frac = tr.fraction * best_frac;
        if full_frac < best_frac {
            best_frac = full_frac;
            best = Some(ChassisHit {
                fraction: full_frac,
                normal: tr.plane_normal,
            });
            if best_frac == 0.0 {
                break;
            }
            active_disp = disp * best_frac;
        }
    }
    best
}

/// `true` when rotating the chassis from `from` to `to` does not sweep any box into a wall it
/// was clear of.
pub(super) fn shapes_rotation_clear(
    from: &ChassisShape,
    to: &ChassisShape,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) -> bool {
    from.boxes[..from.count]
        .iter()
        .zip(&to.boxes[..to.count])
        .all(|(a, b)| {
            let tr = world.trace_world_and_entities(
                a.center,
                b.center,
                -b.half,
                b.half,
                pass_entity_num,
                MASK_PLAYERSOLID,
                false,
            );
            // Ground-like contacts never block steering: the suspension rides over them.
            tr.fraction >= 1.0
                || tr.start_solid
                || tr.all_solid
                || tr.plane_normal.z >= WALL_NORMAL_Z
        })
}

/// `PM_SlideMove`-style compound sweep: move, clip velocity against hit planes (with crease
/// handling), repeat. Returns the first wall normal.
fn slide_chassis(
    shape: &ChassisShape,
    base: Vec3,
    origin: &mut Vec3,
    velocity: &mut Vec3,
    dt: f32,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) -> Option<Vec3> {
    let mut time_left = dt;
    let mut planes = [Vec3::ZERO; MAX_SLIDE_BUMPS];
    let mut num_planes = 0usize;
    let mut wall = None;
    for _ in 0..MAX_SLIDE_BUMPS {
        if velocity.length_squared() < 1e-6 || time_left <= 1e-6 {
            break;
        }
        let disp = *velocity * time_left;
        let Some(hit) = sweep_chassis(shape, *origin - base, disp, world, pass_entity_num) else {
            *origin += disp;
            break;
        };
        *origin += disp * hit.fraction;
        // A downward ground hit often precedes a curb hit in the same sub-step.
        if hit.normal.z < WALL_NORMAL_Z {
            wall.get_or_insert(hit.normal);
        }
        time_left *= 1.0 - hit.fraction;

        let mut clipped = pm_clip_velocity(*velocity, hit.normal, VEHICLE_OVERCLIP);
        for prev in &planes[..num_planes] {
            if clipped.dot(*prev) < 0.0 {
                // Wedged between two planes: slide along their crease.
                let crease = hit.normal.cross(*prev).normalize_or_zero();
                clipped = crease * crease.dot(*velocity);
            }
        }
        if num_planes < planes.len() {
            planes[num_planes] = hit.normal;
            num_planes += 1;
        }
        *velocity = clipped;
    }
    wall
}

/// Move the chassis by `velocity * dt`, stepping up small ledges when a wall blocks it.
pub(super) fn move_chassis(
    spec: &ChassisSpecRef<'_>,
    shape: &ChassisShape,
    state: &mut VehicleMoveState,
    dt: f32,
    grounded: bool,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) {
    let base = state.origin;
    let start_velocity = state.velocity;
    let mut origin = base;
    let mut velocity = start_velocity;
    let block = slide_chassis(
        shape,
        base,
        &mut origin,
        &mut velocity,
        dt,
        world,
        pass_entity_num,
    );

    let hit_wall = block.is_some();
    if hit_wall && grounded && spec.step_height > 0.0 {
        let up = Vec3::new(0.0, 0.0, spec.step_height);
        let lift = spec.step_height
            * sweep_chassis(shape, Vec3::ZERO, up, world, pass_entity_num)
                .map_or(1.0, |h| h.fraction);
        if lift > 0.5 {
            let mut stepped = base + Vec3::new(0.0, 0.0, lift);
            let mut stepped_velocity = start_velocity;
            slide_chassis(
                shape,
                base,
                &mut stepped,
                &mut stepped_velocity,
                dt,
                world,
                pass_entity_num,
            );
            // Settle back down only as far as the ledge allows; the suspension absorbs the rest.
            // Only flat-topped ledges count: stepping onto a steep face would let the hull
            // "stair-climb" slopes it cannot drive up.
            let down = Vec3::new(0.0, 0.0, -lift);
            let settle = sweep_chassis(shape, stepped - base, down, world, pass_entity_num);
            let walkable = settle.is_none_or(|h| h.normal.z >= WALL_NORMAL_Z);
            stepped += down * settle.map_or(1.0, |h| h.fraction);
            let flat_progress = (origin - base).truncate().length_squared();
            let step_progress = (stepped - base).truncate().length_squared();
            // At low speed a complete tick can cover far less than half a unit.
            // Compare relative progress so the driver can start against a curb.
            if walkable && step_progress > flat_progress * 1.001 + 1e-6 {
                origin = stepped;
                velocity = stepped_velocity;
            }
        }
    }

    state.origin = origin;
    state.velocity = velocity;
}

/// Chassis collision boxes for `state` as `(center, half_extents)` pairs.
#[cfg(test)]
#[must_use]
pub(in crate::vehicle) fn chassis_boxes(state: &VehicleMoveState) -> Vec<(Vec3, Vec3)> {
    let frame = HullFrame::new(state.hull_angles);
    let yaw_frame = HullFrame::from_yaw(state.hull_angles.y);
    let spec = state.spec().as_chassis_ref();
    let shape = chassis_shape_from_frames(&spec, state.origin, &frame, &yaw_frame);
    shape.boxes[..shape.count]
        .iter()
        .map(|b| (b.center, b.half))
        .collect()
}
