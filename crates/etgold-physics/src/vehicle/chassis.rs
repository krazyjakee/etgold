//! Deterministic raycast-suspension chassis dynamics behind [`super::vmove`].
//!
//! Each fixed sub-step:
//! 1. Casts one ray per wheel / road-wheel contact probe ([`super::VehicleSpec::suspension_probes`])
//!    down the hull's up axis from just above the chassis clearance. A probe whose wheel sits
//!    within `[-droop, travel]` of the rest contact plane is in contact; its spring (stiffness
//!    from the rest sag, damping from [`super::VehicleSpec::suspension_damping`]) pushes the hull
//!    along its up axis, so landings and bumps bounce and settle instead of snapping.
//! 2. Applies gravity, the spring forces, then throttle / brakes / grip in the hull frame,
//!    scaled by traction (the fraction of probes in contact) and limited by tyre / track
//!    friction, so slopes steeper than [`super::VehicleSpec::max_climb_deg`] slide back.
//! 3. Eases pitch / roll toward the least-squares plane through the wheel contacts (plus brake
//!    dive, launch squat and cornering lean).
//! 4. Moves a compound of axis-aligned chassis boxes (two columns of squares along the hull,
//!    raised by [`super::VehicleSpec::ground_clearance`]) with slide-clipping and a small step-up,
//!    so only walls, rocks and steep terrain block the hull; terrain bumps are left to the probes.
//!
//! Everything is derived from the networked [`VehicleMoveState`] fields (origin, velocity, hull
//! angles, steering) — never from `grounded` / `ground_normal` — so a client replaying from a
//! snapshot reproduces the server bit-for-bit.

mod collision;
mod suspension;
mod water;

use glam::{Vec2, Vec3};

use self::collision::{
    ChassisShape, chassis_shape_from_frames, move_chassis, shapes_rotation_clear, sweep_chassis,
};
use self::suspension::sample_suspension;
use self::water::{WATER_MIN_STEER_AUTH, apply_water_drive, sample_water_buoyancy};
use super::definition::{VehicleBuoyancyDef, VehicleClass};
use super::{
    VehicleMoveInput, VehicleMoveState, VmoveConfig, approach_angle_deg, normalize_deg_360,
    shortest_deg_delta,
};
use crate::clipmap::angle_vectors;
use crate::collision_world::CollisionWorld;

#[cfg(test)]
pub(super) use self::collision::chassis_boxes;

/// Pitch and optional relative yaw limits for a turret/MG seat during [`vmove_single`].
#[derive(Debug, Clone, Copy)]
pub(super) struct SeatPitchRange {
    pub pitch_min_deg: f32,
    pub pitch_max_deg: f32,
    pub yaw_min_deg: Option<f32>,
    pub yaw_max_deg: Option<f32>,
}

/// Zero-allocation borrowed chassis physics view shared by static [`super::VehicleSpec`] and
/// data-driven [`super::DynamicVehicleSpec`].
#[derive(Debug, Clone, Copy)]
pub(super) struct ChassisSpecRef<'a> {
    pub class: VehicleClass,
    pub buoyancy: Option<VehicleBuoyancyDef>,
    pub hull_mins: Vec3,
    pub hull_maxs: Vec3,
    pub ground_clearance: f32,
    pub deck_height: f32,
    pub superstructure_half_length: f32,
    pub suspension_probes: &'a [Vec2],
    pub suspension_sag: f32,
    pub suspension_travel: f32,
    pub suspension_droop: f32,
    pub suspension_damping: f32,
    pub tilt_rate: f32,
    pub body_pitch_per_g: f32,
    pub body_roll_per_g: f32,
    pub max_climb_deg: f32,
    pub max_forward_speed: f32,
    pub max_reverse_speed: f32,
    pub acceleration: f32,
    pub brake_decel: f32,
    pub rolling_drag: f32,
    pub lateral_grip: f32,
    pub tracked: bool,
    pub turn_rate_deg_per_sec: f32,
    pub max_steer_angle_deg: f32,
    pub wheel_radius: f32,
    pub step_height: f32,
    pub turret_slew_deg_per_sec: f32,
    pub turret_pivot_local: Vec3,
    pub has_top_mg: bool,
    pub top_mg_on_turret: bool,
    pub top_mg_slew_deg_per_sec: f32,
    pub driver_pitch: Option<SeatPitchRange>,
    pub gunner_pitch: Option<SeatPitchRange>,
}

/// Upper bound on suspension probes evaluated per vehicle.
const MAX_PROBES: usize = 8;

/// Hull pitch / roll limit in degrees.
const MAX_TILT_DEG: f32 = 45.0;

/// Largest bump-stop / un-embed correction applied in a single sub-step (avoids pops).
const MAX_LIFT_PER_STEP: f32 = 8.0;

/// Below this speed a fully supported, idle vehicle comes to rest (lets the server sleep it).
const REST_SPEED: f32 = 2.0;

/// Maximum residual net heave acceleration (units/s²) still treated as resting.
const REST_ACCEL: f32 = 120.0;

/// An idle driver's vehicle below this forward speed holds itself with the brakes.
const IDLE_HOLD_SPEED: f32 = 24.0;

/// Airborne pitch / roll levelling rate (1/s).
const AIR_LEVEL_RATE: f32 = 1.2;

/// Tyre / track friction margin above the climb angle (holds a parked vehicle a bit steeper).
const GRIP_MARGIN_DEG: f32 = 4.0;

/// Fraction of the uphill gravity pull the drivetrain cancels while throttling uphill.
const HILL_ASSIST: f32 = 0.9;

/// Fraction of top speed lost at the climb limit.
const UPHILL_SPEED_LOSS: f32 = 0.5;

/// Maximum brake dive / launch squat / cornering lean offset in degrees.
const MAX_BODY_MOTION_DEG: f32 = 6.0;

/// Speed (units/s) at which wheeled vehicles reach full steering authority.
const FULL_STEER_SPEED: f32 = 120.0;

/// Steering slew (degrees/s), shared by the rendered wheels and chassis.
const WHEEL_STEER_RATE_DEG: f32 = 180.0;

/// Velocity magnitude clamp guarding against runaway integration.
const MAX_VEHICLE_SPEED: f32 = 4_000.0;

/// Orthonormal hull basis (`forward`, `left`, `up`).
#[derive(Debug, Clone, Copy)]
struct HullFrame {
    fwd: Vec3,
    left: Vec3,
    up: Vec3,
}

impl HullFrame {
    fn new(angles_deg: Vec3) -> Self {
        let (fwd, right, up) = angle_vectors(angles_deg);
        Self {
            fwd,
            left: -right,
            up,
        }
    }

    fn from_yaw(yaw_deg: f32) -> Self {
        const K: f32 = std::f32::consts::TAU / 360.0;
        let angle = f64::from(yaw_deg * K);
        let (sy, cy) = (angle.sin() as f32, angle.cos() as f32);
        Self {
            fwd: Vec3::new(cy, sy, 0.0),
            left: Vec3::new(-sy, cy, 0.0),
            up: Vec3::Z,
        }
    }
}

/// Step the vehicle by one fixed sub-step of `msec` milliseconds using `spec`.
pub(super) fn vmove_single(
    state: &mut VehicleMoveState,
    input: &VehicleMoveInput,
    spec: &ChassisSpecRef<'_>,
    msec: i32,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
    cfg: &VmoveConfig,
) {
    let dt = (msec as f32) * 0.001;
    sanitize_state(state);
    let gravity = if cfg.gravity.is_finite() {
        cfg.gravity.max(0.0)
    } else {
        VmoveConfig::default().gravity
    };

    // Throttle & steering inputs (zeroed if unoccupied or destroyed).
    let driving = input.has_driver && !state.destroyed;
    let throttle = if driving {
        (f32::from(input.forward_move) / 127.0).clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let steer = if driving {
        (f32::from(input.right_move) / 127.0).clamp(-1.0, 1.0)
    } else {
        0.0
    };
    // Both Space (+moveup > 0) and Crouch (+movedown < 0) engage the handbrake.
    let handbrake = !driving || input.up_move != 0;

    let frame = HullFrame::new(state.hull_angles);
    let yaw_frame = HullFrame::from_yaw(state.hull_angles.y);
    let sample = sample_suspension(
        spec,
        state,
        &frame,
        &yaw_frame,
        gravity,
        world,
        pass_entity_num,
    );
    let water = sample_water_buoyancy(spec, state, &frame, gravity, world, pass_entity_num);
    state.grounded = sample.contacts > 0 || water.contacts > 0;
    state.ground_normal = sample.ground_normal;
    let mut traction = sample.traction();
    let water_frac = water.fraction();

    // Bump stop / un-embed: lift the chassis out and absorb downward motion.
    let mut old_shape: Option<ChassisShape> = None;
    // A narrow obstruction can catch the belly between all wheel rays. Give a
    // supported hull enough grip to pull free. Never grant mid-air drive or
    // use the recovery contact to climb another step.
    if driving
        && sample.contacts == 0
        && water.contacts == 0
        && !spec.class.is_watercraft_only()
        && (throttle != 0.0 || steer != 0.0)
        && state.velocity.z.abs() < 16.0
    {
        let shape = chassis_shape_from_frames(spec, state.origin, &frame, &yaw_frame);
        if let Some(hit) = sweep_chassis(&shape, Vec3::ZERO, -Vec3::Z, world, pass_entity_num)
            && hit.normal.z >= collision::WALL_NORMAL_Z
        {
            traction = 0.5;
            state.grounded = true;
            state.ground_normal = hit.normal;
        }
        old_shape = Some(shape);
    }
    if sample.lift > 0.0 {
        let lift = sample.lift.min(MAX_LIFT_PER_STEP);
        let mut shape = chassis_shape_from_frames(spec, state.origin, &frame, &yaw_frame);
        let hit = sweep_chassis(
            &shape,
            Vec3::ZERO,
            Vec3::new(0.0, 0.0, lift),
            world,
            pass_entity_num,
        );
        let applied_lift = lift * hit.map_or(1.0, |h| h.fraction);
        state.origin.z += applied_lift;
        shape.translate_z(applied_lift);
        old_shape = Some(shape);
        let into_ground = state.velocity.dot(frame.up);
        if into_ground < 0.0 {
            state.velocity -= frame.up * into_ground;
        }
    }

    let v_fwd_before = state.velocity.dot(frame.fwd);
    state.velocity.z -= gravity * dt;
    state.velocity += frame.up * (sample.accel * dt);
    if water.contacts > 0 {
        state.velocity.z += water.accel * dt;
    }

    let v_fwd = state.velocity.dot(frame.fwd);
    let v_left = state.velocity.dot(frame.left);
    let v_up = state.velocity.dot(frame.up);
    let (new_fwd, new_left) = if let Some(buoy) = spec.buoyancy
        && water.contacts > 0
    {
        if spec.class.is_amphibious() && traction > 0.0 {
            let (land_fwd, land_left) = apply_drive(
                spec, &frame, v_fwd, v_left, throttle, handbrake, driving, traction, gravity, dt,
            );
            let water_weight = water_frac * (1.0 - 0.65 * traction);
            if water_weight > 0.01 {
                apply_water_drive(
                    buoy,
                    land_fwd,
                    land_left,
                    throttle,
                    handbrake,
                    driving,
                    water_weight,
                    dt,
                )
            } else {
                (land_fwd, land_left)
            }
        } else {
            apply_water_drive(
                buoy, v_fwd, v_left, throttle, handbrake, driving, water_frac, dt,
            )
        }
    } else if spec.class.is_watercraft_only() {
        // Beached watercraft: immobilized on dry land (no throttle drive, strong friction).
        apply_drive(
            spec, &frame, v_fwd, v_left, 0.0, true, false, traction, gravity, dt,
        )
    } else {
        apply_drive(
            spec, &frame, v_fwd, v_left, throttle, handbrake, driving, traction, gravity, dt,
        )
    };
    state.velocity = frame.fwd * new_fwd + frame.left * new_left + frame.up * v_up;
    let long_accel = (new_fwd - v_fwd_before) / dt;

    let turn = steering_fraction(spec, state, steer, driving, dt);
    let yaw_delta = if let Some(buoy) = spec.buoyancy
        && water.contacts > 0
        && !(spec.class.is_amphibious() && traction > 0.5)
    {
        let speed_auth = WATER_MIN_STEER_AUTH
            + (1.0 - WATER_MIN_STEER_AUTH) * (new_fwd.abs() / FULL_STEER_SPEED).clamp(0.0, 1.0);
        // Preserve steering at rest and fade through neutral as the boat
        // backs up instead of flipping the turn rate at -5 u/s.
        let direction = (1.0 + new_fwd / 5.0).clamp(-1.0, 1.0);
        turn * direction * speed_auth * buoy.water_turn_rate * water_frac * dt
    } else if spec.class.is_watercraft_only() {
        0.0
    } else if spec.tracked {
        // Tracks can pivot in place.
        turn * spec.turn_rate_deg_per_sec * traction * dt
    } else {
        let speed = (new_fwd / FULL_STEER_SPEED).clamp(-1.0, 1.0);
        turn * speed * spec.turn_rate_deg_per_sec * traction * dt
    };

    // Pitch / roll toward the wheel-contact or water plane (+ dive, squat, and lateral lean).
    let yaw_rate_rad = (yaw_delta / dt).to_radians();
    let right_accel = -new_fwd * yaw_rate_rad;
    let effective_tilt = sample.tilt.or(water.tilt);
    let (pitch, roll) = update_tilt(
        spec,
        state.hull_angles,
        effective_tilt,
        long_accel,
        right_accel,
        gravity,
        dt,
    );

    // Sweep-check yaw rotation against the chassis boxes and carry velocity with the hull.
    let old_angles = state.hull_angles;
    let mut new_angles = Vec3::new(pitch, normalize_deg_360(old_angles.y + yaw_delta), roll);
    let mut move_shape: Option<ChassisShape> = None;
    if yaw_delta != 0.0 {
        let from = old_shape
            .unwrap_or_else(|| chassis_shape_from_frames(spec, state.origin, &frame, &yaw_frame));
        let new_frame = HullFrame::new(new_angles);
        let new_yaw_frame = HullFrame::from_yaw(new_angles.y);
        let to = chassis_shape_from_frames(spec, state.origin, &new_frame, &new_yaw_frame);
        if shapes_rotation_clear(&from, &to, world, pass_entity_num) {
            move_shape = Some(to);
        } else {
            new_angles.y = old_angles.y;
            if new_angles == old_angles {
                move_shape = Some(from);
            }
        }
    } else if new_angles == old_angles {
        move_shape = old_shape;
    }
    let applied_yaw = shortest_deg_delta(old_angles.y, new_angles.y);
    if applied_yaw != 0.0 {
        let (s, c) = applied_yaw.to_radians().sin_cos();
        let v = state.velocity;
        state.velocity = Vec3::new(v.x * c - v.y * s, v.x * s + v.y * c, v.z);
    }
    state.hull_angles = new_angles;

    let net_heave = sample.accel + water.accel - gravity * frame.up.z;
    let supported = (sample.contacts >= 3 && sample.contacts * 4 >= sample.probes * 3)
        || (water.contacts >= 3 && water.contacts * 4 >= water.probes * 3);
    let resting = supported
        && sample.lift <= 0.0
        && throttle.abs() <= 0.01
        && applied_yaw == 0.0
        && net_heave.abs() < REST_ACCEL
        && state.velocity.length_squared() < REST_SPEED * REST_SPEED;
    if resting {
        state.velocity = Vec3::ZERO;
    } else {
        let shape = move_shape.unwrap_or_else(|| {
            let move_frame = if new_angles == old_angles {
                frame
            } else {
                HullFrame::new(new_angles)
            };
            let move_yaw_frame = if new_angles.y == old_angles.y {
                yaw_frame
            } else {
                HullFrame::from_yaw(new_angles.y)
            };
            chassis_shape_from_frames(spec, state.origin, &move_frame, &move_yaw_frame)
        });
        move_chassis(
            spec,
            &shape,
            state,
            dt,
            sample.contacts > 0,
            world,
            pass_entity_num,
        );
    }

    update_articulation(state, input, spec, dt);
}

/// Replace non-finite kinematics (corrupt snapshots) and wrap pitch / roll into `(-180, 180]`.
fn sanitize_state(state: &mut VehicleMoveState) {
    if !state.origin.is_finite() {
        state.origin = Vec3::ZERO;
    }
    if !state.velocity.is_finite() {
        state.velocity = Vec3::ZERO;
    }
    let speed_sq = state.velocity.length_squared();
    if speed_sq > MAX_VEHICLE_SPEED * MAX_VEHICLE_SPEED {
        state.velocity *= MAX_VEHICLE_SPEED / speed_sq.sqrt();
    }
    let wrap = |a: f32| {
        if a.is_finite() {
            shortest_deg_delta(0.0, a)
        } else {
            0.0
        }
    };
    state.hull_angles = Vec3::new(
        wrap(state.hull_angles.x).clamp(-MAX_TILT_DEG, MAX_TILT_DEG),
        if state.hull_angles.y.is_finite() {
            state.hull_angles.y
        } else {
            0.0
        },
        wrap(state.hull_angles.z).clamp(-MAX_TILT_DEG, MAX_TILT_DEG),
    );
    if !state.steer_angle_deg.is_finite() {
        state.steer_angle_deg = 0.0;
    }
}

/// Move `value` toward zero by at most `step` (never past it).
fn toward_zero(value: f32, step: f32) -> f32 {
    if value.abs() <= step {
        0.0
    } else {
        value - value.signum() * step
    }
}

/// Throttle, brakes, rolling drag, hill hold and lateral grip. Returns the new forward and
/// left velocity components.
#[allow(clippy::too_many_arguments)]
fn apply_drive(
    spec: &ChassisSpecRef<'_>,
    frame: &HullFrame,
    v_fwd: f32,
    v_left: f32,
    throttle: f32,
    handbrake: bool,
    driving: bool,
    traction: f32,
    gravity: f32,
    dt: f32,
) -> (f32, f32) {
    if traction <= 0.0 {
        return (v_fwd, v_left);
    }
    let normal_load = frame.up.z.clamp(0.0, 1.0);
    let grip = (spec.max_climb_deg + GRIP_MARGIN_DEG)
        .clamp(1.0, 80.0)
        .to_radians()
        .tan();
    let friction = grip * gravity * normal_load * traction;
    let climb_limit = gravity * spec.max_climb_deg.clamp(0.0, 80.0).to_radians().sin();
    // Gravity pull along the hull's forward axis (positive when nose-down).
    let slope_pull = -gravity * frame.fwd.z;
    let hold = slope_pull.abs().min(climb_limit);

    let idle_hold = driving && throttle.abs() <= 0.01 && v_fwd.abs() < IDLE_HOLD_SPEED;
    let mut fwd = v_fwd;
    if handbrake || idle_hold {
        let decel = ((spec.brake_decel + hold) * traction).min(friction.max(spec.brake_decel));
        fwd = toward_zero(fwd, decel * dt);
    } else if throttle.abs() > 0.01 {
        let reversing = (throttle > 0.0 && fwd < -4.0) || (throttle < 0.0 && fwd > 4.0);
        let base = if reversing {
            spec.brake_decel
        } else {
            spec.acceleration
        };
        let uphill = throttle * slope_pull < 0.0;
        let assist = if uphill {
            throttle.signum() * hold * HILL_ASSIST * throttle.abs()
        } else {
            0.0
        };
        let accel = ((throttle * base + assist) * traction).clamp(-friction, friction);
        fwd += accel * dt;

        let slope_frac = if uphill && climb_limit > 0.0 {
            (slope_pull.abs() / climb_limit).min(1.0)
        } else {
            0.0
        };
        let cap_scale = 1.0 - UPHILL_SPEED_LOSS * slope_frac;
        let fwd_cap = spec.max_forward_speed * cap_scale;
        let rev_cap = spec.max_reverse_speed * cap_scale;
        let overspeed_step = spec.brake_decel * dt;
        if fwd > fwd_cap {
            fwd = (fwd - overspeed_step).max(fwd_cap);
        } else if fwd < -rev_cap {
            fwd = (fwd + overspeed_step).min(-rev_cap);
        }
    } else {
        fwd *= (1.0 - spec.rolling_drag * traction * dt).max(0.0);
    }

    // Lateral grip: exponential skid decay plus static friction against side slopes.
    let mut left = v_left * (1.0 - spec.lateral_grip * traction * dt).max(0.0);
    left = toward_zero(left, friction * dt);
    (fwd, left)
}

/// Keep the steering ramp in snapshot state so replay resumes mid-turn. Tracks and
/// rudders without a wheel angle use a virtual 27° lock (150 ms from center).
fn steering_fraction(
    spec: &ChassisSpecRef<'_>,
    state: &mut VehicleMoveState,
    steer: f32,
    driving: bool,
    dt: f32,
) -> f32 {
    let lock = if spec.max_steer_angle_deg > 0.0 {
        spec.max_steer_angle_deg
    } else {
        27.0
    };
    let step = WHEEL_STEER_RATE_DEG * dt;
    let angle = state.steer_angle_deg.clamp(-lock, lock);
    // Positive right_move turns clockwise (negative yaw).
    state.steer_angle_deg = angle + (-steer * lock - angle).clamp(-step, step);
    if driving {
        state.steer_angle_deg / lock
    } else {
        0.0
    }
}

/// Ease hull pitch / roll toward the contact plane plus body motion; level slowly in the air.
fn update_tilt(
    spec: &ChassisSpecRef<'_>,
    angles: Vec3,
    plane_tilt: Option<(f32, f32)>,
    long_accel: f32,
    right_accel: f32,
    gravity: f32,
    dt: f32,
) -> (f32, f32) {
    let (pitch, roll) = (angles.x, angles.z);
    let Some((plane_pitch, plane_roll)) = plane_tilt else {
        let level = (1.0 - AIR_LEVEL_RATE * dt).max(0.0);
        return (pitch * level, roll * level);
    };
    let g = gravity.max(1.0);
    let dive =
        (-long_accel / g * spec.body_pitch_per_g).clamp(-MAX_BODY_MOTION_DEG, MAX_BODY_MOTION_DEG);
    let lean =
        (-right_accel / g * spec.body_roll_per_g).clamp(-MAX_BODY_MOTION_DEG, MAX_BODY_MOTION_DEG);
    let target_pitch = (plane_pitch + dive).clamp(-MAX_TILT_DEG, MAX_TILT_DEG);
    let target_roll = (plane_roll + lean).clamp(-MAX_TILT_DEG, MAX_TILT_DEG);
    let rate = (spec.tilt_rate.max(0.0) * dt).min(1.0);
    (
        pitch + (target_pitch - pitch) * rate,
        roll + (target_roll - roll) * rate,
    )
}

/// Clamp a world yaw angle to `[yaw_min, yaw_max]` relative to `base_yaw` when limits are set.
fn clamp_relative_yaw(base_yaw: f32, world_yaw: f32, limits: SeatPitchRange) -> f32 {
    if let (Some(lo), Some(hi)) = (limits.yaw_min_deg, limits.yaw_max_deg) {
        let rel = shortest_deg_delta(base_yaw, world_yaw).clamp(lo, hi);
        normalize_deg_360(base_yaw + rel)
    } else {
        world_yaw
    }
}

/// Slew `current_yaw` toward `target_yaw` by at most `max_slew` degrees, staying inside
/// `[yaw_min, yaw_max]` relative to `base_yaw` when traverse limits are set so limited mounts
/// always sweep across the valid forward arc and never snag on the forbidden rear sector.
fn slew_relative_yaw(
    base_yaw: f32,
    current_yaw: f32,
    target_yaw: f32,
    max_slew: f32,
    limits: SeatPitchRange,
) -> f32 {
    if let (Some(lo), Some(hi)) = (limits.yaw_min_deg, limits.yaw_max_deg) {
        let cur_rel = shortest_deg_delta(base_yaw, current_yaw).clamp(lo, hi);
        let tgt_rel = shortest_deg_delta(base_yaw, target_yaw).clamp(lo, hi);
        let step = (tgt_rel - cur_rel).clamp(-max_slew.abs(), max_slew.abs());
        normalize_deg_360(base_yaw + (cur_rel + step).clamp(lo, hi))
    } else {
        approach_angle_deg(current_yaw, target_yaw, max_slew)
    }
}

/// Turret / top-MG slewing and wheel spin.
fn update_articulation(
    state: &mut VehicleMoveState,
    input: &VehicleMoveInput,
    spec: &ChassisSpecRef<'_>,
    dt: f32,
) {
    // Advance wheel / tread animation phase from signed forward motion.
    if spec.wheel_radius > 0.0 {
        let signed_dist = state.forward_speed() * dt;
        let delta_deg = (signed_dist / spec.wheel_radius).to_degrees();
        state.wheel_spin_deg = normalize_deg_360(state.wheel_spin_deg + delta_deg);
    }

    if state.destroyed {
        return;
    }

    if spec.turret_slew_deg_per_sec > 0.0 {
        if input.has_driver {
            let max_slew = spec.turret_slew_deg_per_sec * dt;
            if let Some(seat0) = spec.driver_pitch {
                state.turret_yaw = slew_relative_yaw(
                    state.hull_angles.y,
                    state.turret_yaw,
                    input.driver_aim_angles.y,
                    max_slew,
                    seat0,
                );
                let target_pitch = input
                    .driver_aim_angles
                    .x
                    .clamp(seat0.pitch_min_deg, seat0.pitch_max_deg);
                let pitch_delta = (target_pitch - state.turret_pitch).clamp(-max_slew, max_slew);
                state.turret_pitch = (state.turret_pitch + pitch_delta)
                    .clamp(seat0.pitch_min_deg, seat0.pitch_max_deg);
            } else {
                state.turret_yaw =
                    approach_angle_deg(state.turret_yaw, input.driver_aim_angles.y, max_slew);
            }
        } else if let Some(seat0) = spec.driver_pitch {
            // Keep a yaw-limited gun inside its hull traverse stops even while coasting driverless.
            state.turret_yaw = clamp_relative_yaw(state.hull_angles.y, state.turret_yaw, seat0);
        }
    }

    if !spec.has_top_mg {
        return;
    }

    let mg_base_yaw = if spec.top_mg_on_turret {
        state.turret_yaw
    } else {
        state.hull_angles.y
    };
    if let Some(mg_aim) = input.top_gunner_aim_angles {
        let max_mg_slew = spec.top_mg_slew_deg_per_sec * dt;
        if let Some(seat1) = spec.gunner_pitch {
            state.top_mg_yaw =
                slew_relative_yaw(mg_base_yaw, state.top_mg_yaw, mg_aim.y, max_mg_slew, seat1);
            let target_pitch = mg_aim.x.clamp(seat1.pitch_min_deg, seat1.pitch_max_deg);
            let delta = (target_pitch - state.top_mg_pitch).clamp(-max_mg_slew, max_mg_slew);
            state.top_mg_pitch =
                (state.top_mg_pitch + delta).clamp(seat1.pitch_min_deg, seat1.pitch_max_deg);
        } else {
            state.top_mg_yaw = approach_angle_deg(state.top_mg_yaw, mg_aim.y, max_mg_slew);
        }
    } else {
        // Unoccupied top MG slowly parks aligned with its mount base (turret or hull).
        state.top_mg_yaw = approach_angle_deg(state.top_mg_yaw, mg_base_yaw, 60.0 * dt);
        state.top_mg_pitch *= (1.0 - 4.0 * dt).max(0.0);
    }
}
