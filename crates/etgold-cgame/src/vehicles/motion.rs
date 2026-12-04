//! Presentation-only vehicle motion (#86): sub-tick pose blending, velocity feed-forward pose
//! smoothing for interpolated hulls, and a client-only cosmetic sprung-body (spring-damper)
//! suspension. Nothing here feeds back into `bg_vmove` prediction or the wire.
//!
//! Strictly pure Rust (Bevy-free) in native id Tech 3 **Z-up `f32`** Quake units / degrees.

use etgold_physics::{
    DynamicVehicleSpec, VehicleMoveState, VehicleType, angle_vectors, shortest_deg_delta,
};
use glam::{Vec2, Vec3};

/// Fixed integration step (s) of [`VehicleSuspensionFx`] (`pmove_msec 8`), so the sprung body
/// responds identically at any render frame rate.
pub const SUSPENSION_STEP_SEC: f32 = 0.008;

/// Chassis jumps larger than this (Quake units) between samples reset the sprung body
/// (respawn / teleport / gross reconciliation) instead of exciting it.
const SUSPENSION_RESET_DIST: f32 = 256.0;

/// Largest horizontal chassis acceleration (units/s²) fed into squat / dive / lean, so a wall
/// impact or a reconciliation hiccup cannot fling the body.
const SUSPENSION_MAX_HORIZONTAL_ACCEL: f32 = 1800.0;

/// Largest vertical chassis velocity change (units/s) per step fed into heave (hard landings).
const SUSPENSION_MAX_VERTICAL_DV: f32 = 450.0;

/// Largest chassis pitch / roll rate change (deg/s) per step fed into the body.
const SUSPENSION_MAX_ANGULAR_DV: f32 = 120.0;

/// Interpolated-hull errors beyond this (Quake units) snap [`VehiclePoseSmoother`].
pub const POSE_SMOOTH_SNAP_DIST: f32 = 160.0;

/// Interpolated-hull angle errors beyond this (degrees) snap [`VehiclePoseSmoother`].
pub const POSE_SMOOTH_SNAP_DEG: f32 = 60.0;

/// Time constant (s) pulling a smoothed hull origin onto its interpolated target after the
/// networked velocity has carried it forward.
pub const POSE_SMOOTH_POSITION_SEC: f32 = 0.09;

/// Time constant (s) pulling smoothed hull angles onto their interpolated target.
pub const POSE_SMOOTH_ANGLE_SEC: f32 = 0.07;

/// Time constant (s) of the low-passed angular rate used as angle feed-forward.
pub const POSE_SMOOTH_RATE_SEC: f32 = 0.12;

/// Tunable spring-damper constants of the client-only cosmetic sprung body for one archetype.
///
/// Frequencies are natural frequencies in Hz, damping values are damping ratios (`< 1` bounces).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SuspensionTuning {
    /// Heave (vertical bounce) natural frequency (Hz).
    pub heave_hz: f32,
    /// Heave damping ratio.
    pub heave_damping: f32,
    /// Pitch (squat / dive) natural frequency (Hz).
    pub pitch_hz: f32,
    /// Pitch damping ratio.
    pub pitch_damping: f32,
    /// Roll (lean) natural frequency (Hz).
    pub roll_hz: f32,
    /// Roll damping ratio.
    pub roll_damping: f32,
    /// Fraction of the chassis' vertical velocity change the body lags behind (bumps, crests,
    /// landings).
    pub vertical_coupling: f32,
    /// Fraction of the chassis' pitch / roll rate change the body lags behind (terrain tilt).
    pub angular_coupling: f32,
    /// Static squat / dive (degrees) per unit/s² of longitudinal acceleration.
    ///
    /// Predicted `vmove` already tilts the chassis by `VehicleSpec::body_pitch_per_g`, so this is
    /// only the small sprung overshoot layered on top (keep it well below that value).
    pub accel_pitch_deg_per_ups2: f32,
    /// Static lean (degrees) per unit/s² of lateral (cornering) acceleration.
    ///
    /// Residual on top of `VehicleSpec::body_roll_per_g`, which `vmove` already applies.
    pub lateral_roll_deg_per_ups2: f32,
    /// Heave clamp (Quake units).
    pub max_heave: f32,
    /// Pitch offset clamp (degrees).
    pub max_pitch_deg: f32,
    /// Roll offset clamp (degrees).
    pub max_roll_deg: f32,
    /// Height above the hull origin (bottom centre) the body pitches / rolls about.
    pub pivot_height: f32,
}

/// Battle Tank: stiff torsion-bar suspension, subtle squat and lean, tracks bounce with the hull.
pub const TANK_SUSPENSION: SuspensionTuning = SuspensionTuning {
    heave_hz: 1.9,
    heave_damping: 0.42,
    pitch_hz: 1.6,
    pitch_damping: 0.36,
    roll_hz: 1.8,
    roll_damping: 0.42,
    vertical_coupling: 0.30,
    angular_coupling: 0.45,
    accel_pitch_deg_per_ups2: 0.002,
    lateral_roll_deg_per_ups2: 0.0015,
    max_heave: 6.0,
    max_pitch_deg: 3.5,
    max_roll_deg: 3.0,
    pivot_height: 28.0,
};

/// Transport Truck: soft leaf springs, noticeable squat / dive, body roll and bed bounce.
pub const TRUCK_SUSPENSION: SuspensionTuning = SuspensionTuning {
    heave_hz: 1.5,
    heave_damping: 0.32,
    pitch_hz: 1.3,
    pitch_damping: 0.30,
    roll_hz: 1.4,
    roll_damping: 0.32,
    vertical_coupling: 0.45,
    angular_coupling: 0.60,
    accel_pitch_deg_per_ups2: 0.003,
    lateral_roll_deg_per_ups2: 0.003,
    max_heave: 9.0,
    max_pitch_deg: 5.0,
    max_roll_deg: 5.5,
    pivot_height: 36.0,
};

/// Sprung-body tuning for `vehicle_type`.
#[must_use]
pub const fn suspension_tuning(vehicle_type: VehicleType) -> &'static SuspensionTuning {
    match vehicle_type {
        VehicleType::Tank => &TANK_SUSPENSION,
        VehicleType::TransportTruck => &TRUCK_SUSPENSION,
    }
}

/// Sprung-body tuning derived from any data-driven [`DynamicVehicleSpec`].
///
/// Built-in `tank` and `transport_truck` specifications return [`TANK_SUSPENSION`] and
/// [`TRUCK_SUSPENSION`] bit-for-bit; custom definitions derive proportional spring rates and pivot
/// height from their drivetrain class, suspension travel/damping, and hull clearance.
#[must_use]
pub fn suspension_tuning_for_spec(spec: &DynamicVehicleSpec) -> SuspensionTuning {
    if let Some(legacy) = spec.legacy_vehicle_type {
        return *suspension_tuning(legacy);
    }
    let mut tuning = if spec.tracked {
        TANK_SUSPENSION
    } else {
        TRUCK_SUSPENSION
    };
    if spec.suspension_travel.is_finite() && spec.suspension_travel > 0.0 {
        tuning.max_heave = (spec.suspension_travel * 0.55).clamp(3.0, 14.0);
    }
    if spec.suspension_damping.is_finite() && spec.suspension_damping > 0.0 {
        let damp = spec.suspension_damping.clamp(0.18, 0.85);
        tuning.heave_damping = damp;
        tuning.pitch_damping = (damp * 0.88).clamp(0.18, 0.80);
        tuning.roll_damping = damp;
    }
    let hull_pivot = spec.hull_mins.z + spec.ground_clearance + 10.0;
    if hull_pivot.is_finite() {
        tuning.pivot_height = hull_pivot.clamp(16.0, 48.0);
    }
    tuning
}

/// Cosmetic sprung-body offset relative to the (unsprung) chassis pose.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SuspensionOffset {
    /// Displacement along the hull's up axis (Quake units, positive = up).
    pub heave: f32,
    /// Extra hull pitch (degrees, id Tech 3: positive = nose down).
    pub pitch_deg: f32,
    /// Extra hull roll (degrees, id Tech 3: positive = right side down).
    pub roll_deg: f32,
}

impl SuspensionOffset {
    /// Component-wise blend toward `other`.
    #[must_use]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        Self {
            heave: self.heave + (other.heave - self.heave) * t,
            pitch_deg: self.pitch_deg + (other.pitch_deg - self.pitch_deg) * t,
            roll_deg: self.roll_deg + (other.roll_deg - self.roll_deg) * t,
        }
    }

    /// `true` when every component is finite.
    #[must_use]
    pub fn is_finite(self) -> bool {
        self.heave.is_finite() && self.pitch_deg.is_finite() && self.roll_deg.is_finite()
    }

    /// Sprung-body pose of `chassis`: pitch / roll about the archetype's pivot height, then heave
    /// along the tilted up axis. Non-finite offsets return the chassis unchanged.
    #[must_use]
    pub fn apply(self, chassis: &VehicleMoveState) -> VehicleMoveState {
        let pivot = suspension_tuning(chassis.vehicle_type).pivot_height;
        self.apply_with_pivot(chassis, pivot)
    }

    /// Sprung-body pose of `chassis` using any data-driven [`DynamicVehicleSpec`]'s pivot height.
    #[must_use]
    pub fn apply_for_spec(
        self,
        chassis: &VehicleMoveState,
        spec: &DynamicVehicleSpec,
    ) -> VehicleMoveState {
        let pivot = suspension_tuning_for_spec(spec).pivot_height;
        self.apply_with_pivot(chassis, pivot)
    }

    /// Sprung-body pose of `chassis` about an explicit `pivot_height` (Quake units above hull
    /// origin). Non-finite offsets or pivots return the chassis unchanged.
    #[must_use]
    pub fn apply_with_pivot(
        self,
        chassis: &VehicleMoveState,
        pivot_height: f32,
    ) -> VehicleMoveState {
        let mut body = chassis.clone();
        if !self.is_finite() || !pivot_height.is_finite() || self == Self::default() {
            return body;
        }
        let (_, _, up_before) = angle_vectors(chassis.hull_angles);
        body.hull_angles.x += self.pitch_deg;
        body.hull_angles.z += self.roll_deg;
        let (_, _, up_after) = angle_vectors(body.hull_angles);
        body.origin = chassis.origin + up_before * pivot_height - up_after * pivot_height
            + up_after * self.heave;
        body
    }
}

/// `a + shortest(a -> b) * t` without wrapping the result (keeps signed pitch / roll signed).
#[must_use]
pub fn lerp_deg(a: f32, b: f32, t: f32) -> f32 {
    a + shortest_deg_delta(a, b) * t
}

/// Component-wise [`lerp_deg`].
#[must_use]
pub fn lerp_angles_deg(a: Vec3, b: Vec3, t: f32) -> Vec3 {
    Vec3::new(
        lerp_deg(a.x, b.x, t),
        lerp_deg(a.y, b.y, t),
        lerp_deg(a.z, b.z, t),
    )
}

/// Component-wise shortest signed angular difference `b - a` in degrees.
#[must_use]
pub fn angle_delta_deg(a: Vec3, b: Vec3) -> Vec3 {
    Vec3::new(
        shortest_deg_delta(a.x, b.x),
        shortest_deg_delta(a.y, b.y),
        shortest_deg_delta(a.z, b.z),
    )
}

/// Blend two vehicle states for presentation (`t = 0` → `a`, `t = 1` → `b`). Angles follow the
/// shortest arc; discrete fields (`command_time`, `grounded`, `destroyed`) come from `b`.
#[must_use]
pub fn lerp_vehicle_state(a: &VehicleMoveState, b: &VehicleMoveState, t: f32) -> VehicleMoveState {
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        1.0
    };
    if a.vehicle_type != b.vehicle_type || t >= 1.0 {
        return b.clone();
    }
    let mut out = b.clone();
    out.origin = a.origin.lerp(b.origin, t);
    out.velocity = a.velocity.lerp(b.velocity, t);
    out.hull_angles = lerp_angles_deg(a.hull_angles, b.hull_angles, t);
    out.turret_yaw = lerp_deg(a.turret_yaw, b.turret_yaw, t);
    out.turret_pitch = lerp_deg(a.turret_pitch, b.turret_pitch, t);
    out.top_mg_yaw = lerp_deg(a.top_mg_yaw, b.top_mg_yaw, t);
    out.top_mg_pitch = lerp_deg(a.top_mg_pitch, b.top_mg_pitch, t);
    out.wheel_spin_deg = lerp_deg(a.wheel_spin_deg, b.wheel_spin_deg, t);
    out.steer_angle_deg = a.steer_angle_deg + (b.steer_angle_deg - a.steer_angle_deg) * t;
    out.ground_normal = a
        .ground_normal
        .lerp(b.ground_normal, t)
        .normalize_or(b.ground_normal);
    out
}

/// Critically damped approach of `current` toward `target` (`SmoothDamp`): frame-rate
/// independent, no overshoot, `velocity` carries the error rate between calls.
#[must_use]
pub fn smooth_damp(
    current: f32,
    target: f32,
    velocity: &mut f32,
    smooth_time: f32,
    dt: f32,
) -> f32 {
    if !current.is_finite() || !target.is_finite() || !velocity.is_finite() {
        *velocity = 0.0;
        return if target.is_finite() { target } else { current };
    }
    if dt <= 0.0 || dt.is_nan() {
        return current;
    }
    let omega = 2.0 / smooth_time.max(1e-4);
    let x = omega * dt;
    let decay = 1.0 / (1.0 + x + 0.48 * x * x + 0.235 * x * x * x);
    let change = current - target;
    let temp = (*velocity + omega * change) * dt;
    *velocity = (*velocity - omega * temp) * decay;
    target + (change + temp) * decay
}

/// Exponential approach factor `1 - e^(-dt / tau)` (frame-rate independent first-order blend).
#[must_use]
pub fn exp_blend(dt: f32, tau: f32) -> f32 {
    if dt <= 0.0 || dt.is_nan() {
        return 0.0;
    }
    if tau <= 0.0 || tau.is_nan() {
        return 1.0;
    }
    1.0 - (-dt / tau).exp()
}

/// Client-only cosmetic spring-damper on a vehicle's rendered hull (#86).
///
/// The chassis pose (physics / prediction / interpolation) is treated as the wheel contact frame
/// and the body as a sprung mass on it: longitudinal acceleration squats / dives the nose,
/// cornering leans the body outward, and vertical / angular chassis jolts (bumps, crests,
/// landings, terrain re-alignment) excite heave, pitch and roll that ring out with the
/// archetype's [`SuspensionTuning`]. Integrated in fixed [`SUSPENSION_STEP_SEC`] steps.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VehicleSuspensionFx {
    /// Chassis `(origin, hull_angles)` at the last integration step.
    last: Option<(Vec3, Vec3)>,
    /// Chassis linear / angular velocity measured over the last step.
    last_velocity: Option<(Vec3, Vec3)>,
    /// Unintegrated time carried to the next call (s).
    accumulator: f32,
    heave: f32,
    heave_vel: f32,
    pitch: f32,
    pitch_vel: f32,
    roll: f32,
    roll_vel: f32,
}

impl VehicleSuspensionFx {
    /// Settle the body and forget the chassis history.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Current sprung-body offset.
    #[must_use]
    pub fn offset(&self) -> SuspensionOffset {
        SuspensionOffset {
            heave: self.heave,
            pitch_deg: self.pitch,
            roll_deg: self.roll,
        }
    }

    /// Move the remembered chassis pose by `delta` (a prediction-chain correction), so the
    /// correction is not mistaken for chassis motion.
    pub fn shift(&mut self, delta: Vec3) {
        if delta.is_finite()
            && let Some((origin, _)) = &mut self.last
        {
            *origin += delta;
        }
    }

    /// Advance the body by `dt` seconds toward the chassis pose `origin` / `hull_angles`,
    /// integrating fixed steps along the straight path from the last stepped pose.
    pub fn advance(&mut self, tuning: &SuspensionTuning, origin: Vec3, hull_angles: Vec3, dt: f32) {
        if !origin.is_finite() || !hull_angles.is_finite() || !dt.is_finite() {
            self.reset();
            return;
        }
        let Some((last_origin, last_angles)) = self.last else {
            self.last = Some((origin, hull_angles));
            self.accumulator = 0.0;
            return;
        };
        if dt <= 0.0 {
            return;
        }
        if dt > 0.25 || last_origin.distance_squared(origin) > SUSPENSION_RESET_DIST.powi(2) {
            self.reset();
            self.last = Some((origin, hull_angles));
            return;
        }
        let total = self.accumulator + dt;
        let steps = ((total + 1e-6) / SUSPENSION_STEP_SEC)
            .floor()
            .clamp(0.0, 64.0) as u32;
        if steps == 0 {
            self.accumulator = total;
            return;
        }
        let mut prev = (last_origin, last_angles);
        for k in 1..=steps {
            let f = ((k as f32 * SUSPENSION_STEP_SEC) / total).min(1.0);
            let pose = (
                last_origin.lerp(origin, f),
                lerp_angles_deg(last_angles, hull_angles, f),
            );
            self.integrate(tuning, prev, pose, SUSPENSION_STEP_SEC);
            prev = pose;
        }
        self.last = Some(prev);
        self.accumulator = (total - steps as f32 * SUSPENSION_STEP_SEC).max(0.0);
        if !self.offset().is_finite() {
            self.reset();
        }
    }

    fn integrate(
        &mut self,
        tuning: &SuspensionTuning,
        prev: (Vec3, Vec3),
        pose: (Vec3, Vec3),
        dt: f32,
    ) {
        let velocity = (pose.0 - prev.0) / dt;
        let angular_velocity = angle_delta_deg(prev.1, pose.1) / dt;
        let Some((last_velocity, last_angular)) =
            self.last_velocity.replace((velocity, angular_velocity))
        else {
            return;
        };

        let dv = velocity - last_velocity;
        let dv_h = Vec2::new(dv.x, dv.y).clamp_length_max(SUSPENSION_MAX_HORIZONTAL_ACCEL * dt);
        let dv_z =
            dv.z.clamp(-SUSPENSION_MAX_VERTICAL_DV, SUSPENSION_MAX_VERTICAL_DV);
        let accel_h = dv_h / dt;
        let dw = (angular_velocity - last_angular).clamp(
            Vec3::splat(-SUSPENSION_MAX_ANGULAR_DV),
            Vec3::splat(SUSPENSION_MAX_ANGULAR_DV),
        );

        let (fwd, right, _) = angle_vectors(Vec3::new(0.0, pose.1.y, 0.0));
        let a_long = accel_h.x * fwd.x + accel_h.y * fwd.y;
        let a_left = -(accel_h.x * right.x + accel_h.y * right.y);
        // Accelerating lifts the nose (negative id pitch), braking dives it; cornering leans the
        // body away from the turn centre (turning left rolls right side down = positive roll).
        let pitch_target = (-tuning.accel_pitch_deg_per_ups2 * a_long)
            .clamp(-tuning.max_pitch_deg, tuning.max_pitch_deg);
        let roll_target = (tuning.lateral_roll_deg_per_ups2 * a_left)
            .clamp(-tuning.max_roll_deg, tuning.max_roll_deg);

        let spring = |hz: f32, zeta: f32, x: f32, v: f32, target: f32| {
            let w = std::f32::consts::TAU * hz.max(0.05);
            w * w * (target - x) - 2.0 * zeta.max(0.0) * w * v
        };
        // Semi-implicit Euler: the body lags chassis jolts by `coupling * dv`.
        self.heave_vel += spring(
            tuning.heave_hz,
            tuning.heave_damping,
            self.heave,
            self.heave_vel,
            0.0,
        ) * dt
            - tuning.vertical_coupling * dv_z;
        self.heave += self.heave_vel * dt;
        self.pitch_vel += spring(
            tuning.pitch_hz,
            tuning.pitch_damping,
            self.pitch,
            self.pitch_vel,
            pitch_target,
        ) * dt
            - tuning.angular_coupling * dw.x;
        self.pitch += self.pitch_vel * dt;
        self.roll_vel += spring(
            tuning.roll_hz,
            tuning.roll_damping,
            self.roll,
            self.roll_vel,
            roll_target,
        ) * dt
            - tuning.angular_coupling * dw.z;
        self.roll += self.roll_vel * dt;

        clamp_axis(&mut self.heave, &mut self.heave_vel, tuning.max_heave);
        clamp_axis(&mut self.pitch, &mut self.pitch_vel, tuning.max_pitch_deg);
        clamp_axis(&mut self.roll, &mut self.roll_vel, tuning.max_roll_deg);
    }
}

/// Clamp `x` to `±limit`, killing the velocity component pushing further out (bump stop).
fn clamp_axis(x: &mut f32, v: &mut f32, limit: f32) {
    let limit = limit.abs();
    if *x > limit {
        *x = limit;
        *v = v.min(0.0);
    } else if *x < -limit {
        *x = -limit;
        *v = v.max(0.0);
    }
}

/// Velocity feed-forward smoothing of an interpolated (remote / ridden) vehicle hull.
///
/// The server stamps a vehicle with the driver's latest usercmd state at each snapshot, so how
/// far it moved between snapshots depends on how many of the driver's packets arrived in that
/// window: lerping snapshot origins gives a stuttering speed. The smoother advances with the
/// networked (physical) velocity and an estimated angular rate, then bleeds the residual error
/// toward the interpolated target, removing the stutter without adding steady-state lag.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct VehiclePoseSmoother {
    pose: Option<(Vec3, Vec3)>,
    last_target_angles: Vec3,
    angular_rate: Vec3,
}

impl VehiclePoseSmoother {
    /// Forget the smoothed pose (next update snaps).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Advance by `dt` seconds toward the interpolated `target_origin` / `target_angles`, moving
    /// with `velocity` (units/s); returns the smoothed `(origin, angles)`.
    pub fn update(
        &mut self,
        target_origin: Vec3,
        target_angles: Vec3,
        velocity: Vec3,
        dt: f32,
    ) -> (Vec3, Vec3) {
        if !target_origin.is_finite() || !target_angles.is_finite() {
            self.reset();
            return (target_origin, target_angles);
        }
        let Some((origin, angles)) = self.pose else {
            return self.snap(target_origin, target_angles);
        };
        if dt <= 0.0 || dt.is_nan() {
            return (origin, angles);
        }
        let dt = dt.min(0.1);
        let velocity = if velocity.is_finite() {
            velocity.clamp_length_max(4096.0)
        } else {
            Vec3::ZERO
        };
        let predicted = origin + velocity * dt;
        let error = target_origin - predicted;
        if error.length_squared() > POSE_SMOOTH_SNAP_DIST.powi(2) {
            return self.snap(target_origin, target_angles);
        }
        let origin = predicted + error * exp_blend(dt, POSE_SMOOTH_POSITION_SEC);

        let raw_rate = (angle_delta_deg(self.last_target_angles, target_angles) / dt)
            .clamp(Vec3::splat(-360.0), Vec3::splat(360.0));
        self.last_target_angles = target_angles;
        self.angular_rate += (raw_rate - self.angular_rate) * exp_blend(dt, POSE_SMOOTH_RATE_SEC);
        let predicted_angles = angles + self.angular_rate * dt;
        let angle_error = angle_delta_deg(predicted_angles, target_angles);
        if angle_error.abs().max_element() > POSE_SMOOTH_SNAP_DEG {
            return self.snap(target_origin, target_angles);
        }
        let angles = predicted_angles + angle_error * exp_blend(dt, POSE_SMOOTH_ANGLE_SEC);
        let angles = Vec3::new(
            wrap_deg_180(angles.x),
            wrap_deg_180(angles.y),
            wrap_deg_180(angles.z),
        );
        self.pose = Some((origin, angles));
        (origin, angles)
    }

    fn snap(&mut self, origin: Vec3, angles: Vec3) -> (Vec3, Vec3) {
        self.pose = Some((origin, angles));
        self.last_target_angles = angles;
        self.angular_rate = Vec3::ZERO;
        (origin, angles)
    }
}

/// Wrap degrees into `(-180, 180]` (keeps accumulated smoothed angles bounded).
fn wrap_deg_180(deg: f32) -> f32 {
    shortest_deg_delta(0.0, deg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(
        fx: &mut VehicleSuspensionFx,
        tuning: &SuspensionTuning,
        poses: &[(Vec3, Vec3)],
        dt: f32,
    ) {
        for &(o, a) in poses {
            fx.advance(tuning, o, a, dt);
        }
    }

    #[test]
    fn suspension_squats_on_throttle_dives_on_brake_and_settles() {
        let tuning = TRUCK_SUSPENSION;
        let mut fx = VehicleSuspensionFx::default();
        // Accelerate along +X (yaw 0) at 270 u/s² for 0.5 s in 8 ms ticks.
        let mut x = 0.0_f32;
        let mut v = 0.0_f32;
        let mut min_pitch = 0.0_f32;
        for _ in 0..62 {
            v += 270.0 * 0.008;
            x += v * 0.008;
            fx.advance(&tuning, Vec3::new(x, 0.0, 0.0), Vec3::ZERO, 0.008);
            min_pitch = min_pitch.min(fx.offset().pitch_deg);
        }
        assert!(min_pitch < -0.3, "throttle lifts the nose: {min_pitch}");
        // Hard braking dives the nose.
        let mut max_pitch = 0.0_f32;
        while v > 0.0 {
            v = (v - 420.0 * 0.008).max(0.0);
            x += v * 0.008;
            fx.advance(&tuning, Vec3::new(x, 0.0, 0.0), Vec3::ZERO, 0.008);
            max_pitch = max_pitch.max(fx.offset().pitch_deg);
        }
        assert!(max_pitch > 0.4, "braking dives the nose: {max_pitch}");
        assert!(max_pitch <= tuning.max_pitch_deg + 1e-4);
        // Parked: the body rings out and comes to rest.
        for _ in 0..500 {
            fx.advance(&tuning, Vec3::new(x, 0.0, 0.0), Vec3::ZERO, 0.008);
        }
        let rest = fx.offset();
        assert!(
            rest.heave.abs() < 0.05 && rest.pitch_deg.abs() < 0.05 && rest.roll_deg.abs() < 0.05
        );
    }

    #[test]
    fn suspension_leans_out_of_turns_and_dips_on_landing() {
        let tuning = TRUCK_SUSPENSION;
        let mut fx = VehicleSuspensionFx::default();
        // Constant-speed left turn (yaw increasing) at 300 u/s, 40 deg/s.
        let mut pos = Vec3::ZERO;
        let mut yaw = 0.0_f32;
        let mut max_roll = 0.0_f32;
        for _ in 0..150 {
            yaw += 40.0 * 0.008;
            let (fwd, _, _) = angle_vectors(Vec3::new(0.0, yaw, 0.0));
            pos += fwd * 300.0 * 0.008;
            fx.advance(&tuning, pos, Vec3::new(0.0, yaw, 0.0), 0.008);
            max_roll = max_roll.max(fx.offset().roll_deg);
        }
        assert!(
            max_roll > 0.3,
            "left turn rolls the right side down: {max_roll}"
        );

        // Landing: falling at 300 u/s, then stopped by the ground.
        let mut fx = VehicleSuspensionFx::default();
        let mut z = 200.0_f32;
        for _ in 0..20 {
            z -= 300.0 * 0.008;
            fx.advance(&tuning, Vec3::new(0.0, 0.0, z), Vec3::ZERO, 0.008);
        }
        let mut min_heave = f32::MAX;
        for _ in 0..60 {
            fx.advance(&tuning, Vec3::new(0.0, 0.0, z), Vec3::ZERO, 0.008);
            min_heave = min_heave.min(fx.offset().heave);
        }
        assert!(min_heave < -2.0, "landing compresses the body: {min_heave}");
        assert!(min_heave >= -tuning.max_heave - 1e-4);
    }

    #[test]
    fn suspension_is_frame_rate_independent_and_resets_on_teleport() {
        let tuning = TANK_SUSPENSION;
        // The same 1 s chassis path at 125 Hz vs 50 Hz input ends in (nearly) the same body.
        let path = |t: f32| Vec3::new(0.5 * 215.0 * t * t, 0.0, (t * 7.0).sin() * 6.0);
        let mut fast = VehicleSuspensionFx::default();
        let mut slow = VehicleSuspensionFx::default();
        let fast_poses: Vec<_> = (0..=125)
            .map(|i| (path(i as f32 * 0.008), Vec3::ZERO))
            .collect();
        let slow_poses: Vec<_> = (0..=50)
            .map(|i| (path(i as f32 * 0.02), Vec3::ZERO))
            .collect();
        feed(&mut fast, &tuning, &fast_poses, 0.008);
        feed(&mut slow, &tuning, &slow_poses, 0.02);
        let (a, b) = (fast.offset(), slow.offset());
        assert!((a.heave - b.heave).abs() < 0.6, "{a:?} vs {b:?}");
        assert!((a.pitch_deg - b.pitch_deg).abs() < 0.4, "{a:?} vs {b:?}");

        // A respawn-sized jump resets instead of slamming the body.
        fast.advance(&tuning, Vec3::new(5000.0, 0.0, 0.0), Vec3::ZERO, 0.008);
        assert_eq!(fast.offset(), SuspensionOffset::default());
        // Non-finite input never propagates.
        fast.advance(&tuning, Vec3::NAN, Vec3::ZERO, 0.008);
        assert!(fast.offset().is_finite());
    }

    #[test]
    fn offset_apply_pitches_about_the_pivot_and_heaves_along_up() {
        let chassis = VehicleMoveState::spawn(
            VehicleType::TransportTruck,
            Vec3::new(10.0, 20.0, 30.0),
            0.0,
            0,
        );
        let body = SuspensionOffset {
            heave: 3.0,
            ..Default::default()
        }
        .apply(&chassis);
        assert!((body.origin - Vec3::new(10.0, 20.0, 33.0)).length() < 1e-4);
        let pitched = SuspensionOffset {
            pitch_deg: 4.0,
            ..Default::default()
        }
        .apply(&chassis);
        assert!((pitched.hull_angles.x - 4.0).abs() < 1e-5);
        // Rotating about a raised pivot shifts the origin backward when the nose dips.
        assert!(pitched.origin.x < chassis.origin.x);
        assert_eq!(SuspensionOffset::default().apply(&chassis), chassis);
    }

    #[test]
    fn pose_smoother_removes_uneven_snapshot_steps_without_steady_lag() {
        // A hull moving at 260 u/s stamped into 50 ms snapshots at the driver's last usercmd
        // time, which alternately lags the snapshot by 0 / 15 ms (uneven packet batching): the
        // lerped target alternates 1.3x / 0.7x speed. Sampled at 8 ms render frames.
        let mut sm = VehiclePoseSmoother::default();
        let speed = 260.0_f32;
        let mut t = 0.0_f32;
        let snap_pos = |k: i32| speed * (k as f32 * 0.05 - if k % 2 == 0 { 0.0 } else { 0.015 });
        let target_at = |t: f32| {
            let k = (t / 0.05).floor() as i32;
            let frac = t / 0.05 - k as f32;
            snap_pos(k) + (snap_pos(k + 1) - snap_pos(k)) * frac
        };
        let mut max_step_dev = 0.0_f32;
        let mut last = None;
        for _ in 0..250 {
            t += 0.008;
            let target = Vec3::new(target_at(t), 0.0, 0.0);
            let (o, _) = sm.update(target, Vec3::ZERO, Vec3::new(speed, 0.0, 0.0), 0.008);
            if let Some(prev) = last {
                let step: f32 = o.x - prev;
                max_step_dev = max_step_dev.max((step - speed * 0.008).abs());
            }
            last = Some(o.x);
        }
        // Raw target steps deviate by 30% (0.62 u per frame); the smoothed path much less.
        assert!(max_step_dev < 0.35, "{max_step_dev}");
        // Teleports snap.
        let (o, _) = sm.update(Vec3::new(9000.0, 0.0, 0.0), Vec3::ZERO, Vec3::ZERO, 0.008);
        assert_eq!(o, Vec3::new(9000.0, 0.0, 0.0));
        // Constant yaw rate is tracked without lag after settling.
        let mut sm = VehiclePoseSmoother::default();
        let mut yaw = 0.0_f32;
        let mut out = Vec3::ZERO;
        for _ in 0..200 {
            yaw += 50.0 * 0.008;
            out = sm
                .update(Vec3::ZERO, Vec3::new(0.0, yaw, 0.0), Vec3::ZERO, 0.008)
                .1;
        }
        assert!(
            shortest_deg_delta(out.y, yaw).abs() < 1.0,
            "{} vs {yaw}",
            out.y
        );
    }

    #[test]
    fn smooth_damp_and_lerp_helpers_are_stable() {
        let mut v = 0.0;
        let mut x = 0.0;
        for _ in 0..200 {
            x = smooth_damp(x, 16.0, &mut v, 0.16, 0.008);
        }
        assert!((x - 16.0).abs() < 0.01);
        let mut v = 0.0;
        assert_eq!(
            smooth_damp(1.0, 5.0, &mut v, 0.1, 0.0),
            1.0,
            "no time, no motion"
        );
        assert_eq!(smooth_damp(f32::NAN, 5.0, &mut v, 0.1, 0.008), 5.0);
        assert!((lerp_deg(350.0, 10.0, 0.5) - 360.0).abs() < 1e-4);
        assert!((lerp_deg(-5.0, 5.0, 0.5)).abs() < 1e-5);
        let a = VehicleMoveState::spawn(VehicleType::Tank, Vec3::ZERO, 350.0, 100);
        let mut b = VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(8.0, 0.0, 0.0), 10.0, 108);
        b.hull_angles.x = -4.0;
        let mid = lerp_vehicle_state(&a, &b, 0.5);
        assert_eq!(mid.origin, Vec3::new(4.0, 0.0, 0.0));
        assert!((mid.hull_angles.y - 360.0).abs() < 1e-3);
        assert!((mid.hull_angles.x + 2.0).abs() < 1e-5);
        assert_eq!(mid.command_time, 108);
        assert_eq!(lerp_vehicle_state(&a, &b, 1.0), b);
    }
}
