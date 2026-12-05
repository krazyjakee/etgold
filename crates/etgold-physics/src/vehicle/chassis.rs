//! Deterministic raycast-suspension chassis dynamics behind [`super::vmove`] (#86).
//!
//! Each fixed sub-step:
//! 1. Casts one ray per wheel / road-wheel contact probe ([`VehicleSpec::suspension_probes`])
//!    down the hull's up axis from just above the chassis clearance. A probe whose wheel sits
//!    within `[-droop, travel]` of the rest contact plane is in contact; its spring (stiffness
//!    from the rest sag, damping from [`VehicleSpec::suspension_damping`]) pushes the hull along
//!    its up axis, so landings and bumps bounce and settle instead of snapping.
//! 2. Applies gravity, the spring forces, then throttle / brakes / grip in the hull frame,
//!    scaled by traction (the fraction of probes in contact) and limited by tyre / track
//!    friction, so slopes steeper than [`VehicleSpec::max_climb_deg`] slide back.
//! 3. Eases pitch / roll toward the least-squares plane through the wheel contacts (plus brake
//!    dive, launch squat and cornering lean).
//! 4. Moves a compound of axis-aligned chassis boxes (two columns of squares along the hull,
//!    raised by [`VehicleSpec::ground_clearance`]) with slide-clipping and a small step-up, so
//!    only walls, rocks and steep terrain block the hull; terrain bumps are left to the probes.
//!
//! Everything is derived from the networked [`VehicleMoveState`] fields (origin, velocity, hull
//! angles, steering) — never from `grounded` / `ground_normal` — so a client replaying from a
//! snapshot reproduces the server bit-for-bit.

use glam::{Vec2, Vec3};

use super::definition::{VehicleBuoyancyDef, VehicleClass};
use super::{
    VehicleMoveInput, VehicleMoveState, VmoveConfig, approach_angle_deg, normalize_deg_360,
    shortest_deg_delta,
};
use crate::clipmap::angle_vectors;
use crate::collision_world::CollisionWorld;
use crate::contents::{CONTENTS_PLAYERCLIP, CONTENTS_WATER, MASK_PLAYERSOLID, MASK_SOLID};
use crate::slide::pm_clip_velocity;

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

/// Upper bound on chassis collision boxes (two columns of rows).
const MAX_CHASSIS_BOXES: usize = 12;

/// Probes start this far above the chassis clearance (above any obstacle the chassis lets by).
const PROBE_MOUNT_ABOVE_CLEARANCE: f32 = 8.0;

/// Content mask for suspension probes: world geometry and other hulls, never player bodies.
const PROBE_MASK: u32 = MASK_SOLID | CONTENTS_PLAYERCLIP;

/// Hull pitch / roll limit in degrees.
const MAX_TILT_DEG: f32 = 45.0;

/// Upward correction per step when a probe's mount point starts inside solid geometry.
const EMBEDDED_PROBE_LIFT: f32 = 4.0;

/// Largest bump-stop / un-embed correction applied in a single sub-step (avoids pops).
const MAX_LIFT_PER_STEP: f32 = 8.0;

/// Below this speed a fully supported, idle vehicle comes to rest (lets the server sleep it).
const REST_SPEED: f32 = 2.0;

/// Maximum residual net heave acceleration (units/s²) still treated as resting.
const REST_ACCEL: f32 = 120.0;

/// An idle driver's vehicle below this forward speed holds itself with the brakes.
const IDLE_HOLD_SPEED: f32 = 24.0;

/// Chassis boxes keep at least this much clearance over the wheel plane when the hull tilts.
const CHASSIS_BOTTOM_MARGIN: f32 = 6.0;

/// Minimum chassis box half height.
const MIN_CHASSIS_BOX_HALF_HEIGHT: f32 = 4.0;

/// Slide-move clip iterations per sub-step.
const MAX_SLIDE_BUMPS: usize = 4;

/// Contact normals with `z` below this count as walls (eligible for step-up).
const WALL_NORMAL_Z: f32 = 0.7;

/// id Tech 3 slide overclip (`OVERCLIP`).
const VEHICLE_OVERCLIP: f32 = 1.001;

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

/// Visual front-wheel steering slew (degrees/s).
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

/// Result of one suspension probe pass.
#[derive(Debug, Clone, Copy)]
struct SuspensionSample {
    /// Probes whose wheel is within suspension range of the ground.
    contacts: usize,
    /// Probes evaluated.
    probes: usize,
    /// Summed spring + damper acceleration along the hull up axis (units/s²).
    accel: f32,
    /// Bump-stop / un-embed correction to apply along world `+Z` (units).
    lift: f32,
    /// Target `(pitch, roll)` in degrees from the wheel-contact plane (when any contact).
    tilt: Option<(f32, f32)>,
    /// Mean contact surface normal (`+Z` when airborne).
    ground_normal: Vec3,
}

impl SuspensionSample {
    fn traction(&self) -> f32 {
        if self.contacts == 0 || self.probes == 0 {
            0.0
        } else {
            (self.contacts as f32 / self.probes as f32).sqrt()
        }
    }
}

/// Result of one water-buoyancy probe pass for [`VehicleClass::Watercraft`] /
/// [`VehicleClass::Amphibious`] vehicles.
#[derive(Debug, Clone, Copy, Default)]
struct WaterSample {
    /// Probes currently immersed in `CONTENTS_WATER`.
    contacts: usize,
    /// Total probes evaluated.
    probes: usize,
    /// Summed upward buoyancy + vertical water-damping acceleration along world `+Z` (units/s²).
    accel: f32,
    /// Target horizontal `(pitch, roll)` in degrees when floating on water.
    tilt: Option<(f32, f32)>,
}

impl WaterSample {
    fn fraction(&self) -> f32 {
        if self.contacts == 0 || self.probes == 0 {
            0.0
        } else {
            self.contacts as f32 / self.probes as f32
        }
    }
}

/// Binary search iterations used to locate the `CONTENTS_WATER` surface height above a probe.
const WATER_SURFACE_SEARCH_STEPS: usize = 10;

/// Vertical ceiling (Quake units above hull top) checked when locating a water surface.
const WATER_SURFACE_SEARCH_CEILING: f32 = 256.0;

/// Maximum upward buoyancy acceleration expressed as a multiple of `gravity`.
const MAX_BUOYANCY_G_MULT: f32 = 3.5;

/// Vertical damping ratio for water heave oscillations (`0.85` = heavily damped marine settling).
const WATER_HEAVE_DAMPING_RATIO: f32 = 0.85;

/// Baseline rudder/thrust steering authority at zero speed in water (`0..=1`).
const WATER_MIN_STEER_AUTH: f32 = 0.35;

/// One world-axial chassis collision box.
#[derive(Debug, Clone, Copy, Default)]
struct ChassisBox {
    center: Vec3,
    half: Vec3,
}

/// Compound chassis collision volume at one pose.
#[derive(Debug, Clone, Copy)]
struct ChassisShape {
    boxes: [ChassisBox; MAX_CHASSIS_BOXES],
    count: usize,
}

impl ChassisShape {
    fn translate_z(&mut self, dz: f32) {
        for b in &mut self.boxes[..self.count] {
            b.center.z += dz;
        }
    }
}

/// Nearest blocking hit of a compound chassis sweep.
#[derive(Debug, Clone, Copy)]
struct ChassisHit {
    fraction: f32,
    normal: Vec3,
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

    // 1. Suspension probes and optional water-buoyancy probes at the current pose.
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
    let traction = sample.traction();
    let water_frac = water.fraction();

    // 2. Bump stop / un-embed: lift the chassis out and absorb downward motion.
    let mut old_shape: Option<ChassisShape> = None;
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

    // 3. Gravity, suspension spring, and marine buoyancy forces.
    let v_fwd_before = state.velocity.dot(frame.fwd);
    state.velocity.z -= gravity * dt;
    state.velocity += frame.up * (sample.accel * dt);
    if water.contacts > 0 {
        state.velocity.z += water.accel * dt;
    }

    // 4. Drivetrain, marine propulsion, brakes and grip in the hull frame.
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

    // 5. Steering (marine rudder/thrust in water, beached lock on dry land for watercraft).
    let yaw_delta = if let Some(buoy) = spec.buoyancy
        && water.contacts > 0
        && !(spec.class.is_amphibious() && traction > 0.5)
    {
        state.steer_angle_deg = 0.0;
        let speed_auth = WATER_MIN_STEER_AUTH
            + (1.0 - WATER_MIN_STEER_AUTH) * (new_fwd.abs() / FULL_STEER_SPEED).clamp(0.0, 1.0);
        let dir_sign = if new_fwd >= -5.0 { 1.0 } else { -1.0 };
        -steer * dir_sign * speed_auth * buoy.water_turn_rate * water_frac * dt
    } else if spec.class.is_watercraft_only() {
        state.steer_angle_deg = 0.0;
        0.0
    } else {
        steer_yaw(spec, state, steer, new_fwd, traction, dt)
    };

    // 6. Pitch / roll toward the wheel-contact or water plane (+ dive, squat and lean).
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

    // 7. Rotate (yaw sweep-checked against the chassis boxes) and carry velocity with the hull.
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

    // 8. Come to rest, or move the chassis with slide-clipping and step-up.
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

    // 9. Wheel spin and turret / top-MG slewing.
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

/// Sample `CONTENTS_WATER` immersion at each suspension probe and compute deterministic upward
/// buoyancy + vertical damping acceleration for floating vehicles.
fn sample_water_buoyancy(
    spec: &ChassisSpecRef<'_>,
    state: &VehicleMoveState,
    frame: &HullFrame,
    gravity: f32,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) -> WaterSample {
    let Some(buoy) = spec.buoyancy else {
        return WaterSample::default();
    };
    if !spec.class.can_float() {
        return WaterSample::default();
    }
    let probes = &spec.suspension_probes[..spec.suspension_probes.len().min(MAX_PROBES)];
    let mut sample = WaterSample {
        contacts: 0,
        probes: probes.len(),
        accel: 0.0,
        tilt: None,
    };
    if probes.is_empty() {
        return sample;
    }

    let n = probes.len() as f32;
    let draft = buoy.draft.max(1.0);
    let stiffness = buoy.buoyancy_stiffness.max(1.0);
    let vert_damping = 2.0 * WATER_HEAVE_DAMPING_RATIO * stiffness.sqrt();
    let search_top = state.origin.z + spec.hull_maxs.z + WATER_SURFACE_SEARCH_CEILING;

    for probe in probes {
        let keel =
            state.origin + frame.fwd * probe.x + frame.left * probe.y + frame.up * spec.hull_mins.z;
        let low_probe = Vec3::new(keel.x, keel.y, keel.z + 1.0);
        if (world.point_contents_world_and_entities(low_probe, pass_entity_num) & CONTENTS_WATER)
            == 0
        {
            continue;
        }
        let mut lo = low_probe.z;
        let mut hi = search_top.max(lo + draft + 16.0);
        let water_z = if (world.point_contents_world_and_entities(
            Vec3::new(keel.x, keel.y, hi),
            pass_entity_num,
        ) & CONTENTS_WATER)
            != 0
        {
            hi
        } else {
            for _ in 0..WATER_SURFACE_SEARCH_STEPS {
                let mid = 0.5 * (lo + hi);
                if (world.point_contents_world_and_entities(
                    Vec3::new(keel.x, keel.y, mid),
                    pass_entity_num,
                ) & CONTENTS_WATER)
                    != 0
                {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            lo
        };

        let immersion = (water_z - keel.z).max(0.0);
        let probe_accel = if immersion >= draft {
            let excess = immersion - draft;
            (gravity + stiffness * excess - vert_damping * state.velocity.z)
                .clamp(0.0, gravity * MAX_BUOYANCY_G_MULT)
        } else {
            let frac = (immersion / draft).clamp(0.0, 1.0);
            let deficit = draft - immersion;
            let spring = (gravity * frac - stiffness * deficit * 0.25).max(0.0);
            (spring - vert_damping * frac * state.velocity.z).max(0.0)
        };
        sample.accel += probe_accel / n;
        sample.contacts += 1;
    }

    if sample.contacts > 0 {
        sample.tilt = Some((0.0, 0.0));
    }
    sample
}

/// Hydrodynamic propulsion, reverse braking, and keel lateral drag in water.
#[allow(clippy::too_many_arguments)]
fn apply_water_drive(
    buoy: VehicleBuoyancyDef,
    v_fwd: f32,
    v_left: f32,
    throttle: f32,
    handbrake: bool,
    driving: bool,
    water_frac: f32,
    dt: f32,
) -> (f32, f32) {
    let frac = water_frac.clamp(0.0, 1.0);
    if frac <= 0.0 {
        return (v_fwd, v_left);
    }
    let drag = buoy.water_drag.max(0.05) * frac;
    let max_fwd = buoy.water_max_speed.max(1.0);
    let max_rev = max_fwd * 0.45;
    let mut fwd = v_fwd;
    if handbrake || !driving {
        fwd *= (1.0 - drag * 2.5 * dt).max(0.0);
    } else if throttle.abs() > 0.01 {
        let reversing = (throttle > 0.0 && fwd < -4.0) || (throttle < 0.0 && fwd > 4.0);
        let thrust = if reversing {
            buoy.water_accel * 1.5
        } else {
            buoy.water_accel
        };
        fwd += throttle * thrust * frac * dt;
        // Apply light ambient water drag only when exceeding speed caps or coasting.
        let overspeed_step = buoy.water_accel * 1.5 * dt;
        if fwd > max_fwd {
            fwd = (fwd - overspeed_step).max(max_fwd);
        } else if fwd < -max_rev {
            fwd = (fwd + overspeed_step).min(-max_rev);
        }
    } else {
        fwd *= (1.0 - drag * dt).max(0.0);
    }
    let left = v_left * (1.0 - drag * 2.5 * dt).max(0.0);
    (fwd, left)
}

/// Cast every suspension probe and accumulate spring forces, bump-stop lift and contact plane.
fn sample_suspension(
    spec: &ChassisSpecRef<'_>,
    state: &VehicleMoveState,
    frame: &HullFrame,
    yaw_frame: &HullFrame,
    gravity: f32,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) -> SuspensionSample {
    let probes = &spec.suspension_probes[..spec.suspension_probes.len().min(MAX_PROBES)];
    let mut sample = SuspensionSample {
        contacts: 0,
        probes: probes.len(),
        accel: 0.0,
        lift: 0.0,
        tilt: None,
        ground_normal: Vec3::Z,
    };
    if probes.is_empty() {
        return sample;
    }

    let sag = spec.suspension_sag.max(1.0);
    let travel = spec.suspension_travel.max(0.0);
    let droop = spec.suspension_droop.max(0.0);
    let mount_z = spec.ground_clearance.max(travel) + PROBE_MOUNT_ABOVE_CLEARANCE;
    let ray_len = mount_z + droop;
    let n = probes.len() as f32;
    // Per-probe stiffness so the whole vehicle rests at `sag`, and per-probe damping giving the
    // configured heave damping ratio.
    let stiffness = gravity / (n * sag);
    let omega = (gravity / sag).sqrt();
    let damping = 2.0 * spec.suspension_damping.max(0.0) * omega / n;
    let max_compression = sag + travel;
    let heave_speed = state.velocity.dot(frame.up);

    let mut points = [Vec3::ZERO; MAX_PROBES];
    let mut normal_sum = Vec3::ZERO;
    for (slot, probe) in points.iter_mut().zip(probes) {
        let mount = state.origin + frame.fwd * probe.x + frame.left * probe.y + frame.up * mount_z;
        let end = mount - frame.up * ray_len;
        let tr = world.trace_world_and_entities(
            mount,
            end,
            Vec3::ZERO,
            Vec3::ZERO,
            pass_entity_num,
            PROBE_MASK,
            false,
        );
        let contact_point = if tr.start_solid || tr.all_solid {
            // Mount buried in geometry: fully bottomed, climb out gradually.
            sample.lift = sample.lift.max(EMBEDDED_PROBE_LIFT);
            sample.contacts += 1;
            sample.accel += (stiffness * max_compression - damping * heave_speed).max(0.0);
            normal_sum += frame.up;
            mount
        } else if tr.fraction < 1.0 {
            let wheel_z = mount_z - tr.fraction * ray_len;
            let mut compression = sag + wheel_z;
            if compression > max_compression {
                sample.lift = sample.lift.max(compression - max_compression);
                compression = max_compression;
            }
            sample.contacts += 1;
            sample.accel += (stiffness * compression.max(0.0) - damping * heave_speed).max(0.0);
            normal_sum += tr.plane_normal;
            tr.end_pos
        } else {
            // Hanging wheel at full droop (lets an unsupported end sag under gravity).
            end
        };
        let rel = contact_point - state.origin;
        *slot = Vec3::new(rel.dot(yaw_frame.fwd), rel.dot(yaw_frame.left), rel.z);
    }

    if sample.contacts > 0 {
        sample.ground_normal = normal_sum.normalize_or(Vec3::Z);
        sample.tilt = fit_contact_plane(&points[..probes.len()]);
    }
    sample
}

/// Least-squares plane `z = a + b·x + c·y` through contact points given in the yaw-aligned
/// horizontal frame; returns the hull `(pitch, roll)` in degrees that lies flat on it.
fn fit_contact_plane(points: &[Vec3]) -> Option<(f32, f32)> {
    if points.len() < 3 {
        return None;
    }
    let inv_n = 1.0 / points.len() as f32;
    let mean = points.iter().fold(Vec3::ZERO, |acc, p| acc + *p) * inv_n;
    let (mut sxx, mut sxy, mut syy, mut sxz, mut syz) = (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for p in points {
        let d = *p - mean;
        sxx += d.x * d.x;
        sxy += d.x * d.y;
        syy += d.y * d.y;
        sxz += d.x * d.z;
        syz += d.y * d.z;
    }
    let det = sxx * syy - sxy * sxy;
    if !det.is_finite() || det <= 1e-3 {
        return None;
    }
    let slope_fwd = (sxz * syy - syz * sxy) / det;
    let slope_left = (syz * sxx - sxz * sxy) / det;
    if !(slope_fwd.is_finite() && slope_left.is_finite()) {
        return None;
    }
    // id Tech 3 pitch is positive nose-down; roll is positive right-side-down.
    Some((
        (-slope_fwd.atan().to_degrees()).clamp(-MAX_TILT_DEG, MAX_TILT_DEG),
        slope_left
            .atan()
            .to_degrees()
            .clamp(-MAX_TILT_DEG, MAX_TILT_DEG),
    ))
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

/// Update the visual steering angle and return the hull yaw change for this sub-step.
fn steer_yaw(
    spec: &ChassisSpecRef<'_>,
    state: &mut VehicleMoveState,
    steer: f32,
    fwd_speed: f32,
    traction: f32,
    dt: f32,
) -> f32 {
    if spec.tracked {
        // Tracked vehicles (Tank) neutral-steer in place; positive right_move turns right.
        state.steer_angle_deg = 0.0;
        return -steer * spec.turn_rate_deg_per_sec * traction * dt;
    }
    // Wheeled vehicles: steering rate scales with motion and flips in reverse.
    let target_wheel = -steer * spec.max_steer_angle_deg;
    let wheel_step = WHEEL_STEER_RATE_DEG * dt;
    state.steer_angle_deg += (target_wheel - state.steer_angle_deg).clamp(-wheel_step, wheel_step);
    let speed_factor = (fwd_speed.abs() / FULL_STEER_SPEED).clamp(0.0, 1.0);
    let dir_sign = if fwd_speed >= -1.0 { 1.0 } else { -1.0 };
    -steer * dir_sign * speed_factor * spec.turn_rate_deg_per_sec * traction * dt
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

/// Build the compound chassis volume: two columns of world-axial squares along the hull
/// footprint (placed by hull yaw), spanning from the tilted clearance plane to the deck (or the
/// superstructure top over the turret).
fn chassis_shape_from_frames(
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
fn sweep_chassis(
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
fn shapes_rotation_clear(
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
/// handling), repeat. Returns the first blocking plane normal.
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
    let mut first_block = None;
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
        first_block.get_or_insert(hit.normal);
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
    first_block
}

/// Move the chassis by `velocity * dt`, stepping up small ledges when a wall blocks it.
fn move_chassis(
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

    let hit_wall = block.is_some_and(|n| n.z < WALL_NORMAL_Z);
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
            if walkable && step_progress > flat_progress + 0.25 {
                origin = stepped;
                velocity = stepped_velocity;
            }
        }
    }

    state.origin = origin;
    state.velocity = velocity;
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

/// Turret / top-MG slewing and wheel spin (unchanged articulation behaviour).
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

/// Chassis collision boxes for `state` as `(center, half_extents)` pairs.
#[cfg(test)]
#[must_use]
pub(super) fn chassis_boxes(state: &VehicleMoveState) -> Vec<(Vec3, Vec3)> {
    let frame = HullFrame::new(state.hull_angles);
    let yaw_frame = HullFrame::from_yaw(state.hull_angles.y);
    let spec = state.spec().as_chassis_ref();
    let shape = chassis_shape_from_frames(&spec, state.origin, &frame, &yaw_frame);
    shape.boxes[..shape.count]
        .iter()
        .map(|b| (b.center, b.half))
        .collect()
}
