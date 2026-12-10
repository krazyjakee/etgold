//! `script_mover` escort hull-offset solver, tank top MG `MOUNT` controller, and
//! wait-board-ride-disembark state machine for Classic W:ET trams, trains, boats, and lifts.
//!
//! Pure Rust (Bevy-free), native id Tech 3 right-handed **Z-up** (`glam::Vec3`).

use etgold_physics::{CollisionWorld, MASK_PLAYERSOLID, normalize_deg_360, shortest_deg_delta};
use glam::{Vec2, Vec3};

use crate::bots::classic_modes::{
    DEFAULT_MG42_HALF_HARC_DEG, DEFAULT_VEHICLE_ESCORT_RADIUS, EmplacementArcParams,
};
use crate::bots::locomotion::look_angles_to;

/// Minimum lateral/longitudinal clearance (Quake units) kept outside a `script_mover` hull so an
/// escorting bot is never bumped or crushed by tracks/tires (18u player half-width + 16u margin).
pub const MOVER_CRUSH_MARGIN: f32 = 34.0;

/// Lookahead time (seconds) projected along a `script_mover`'s velocity vector to form its forward
/// crush corridor.
pub const MOVER_FORWARD_CRUSH_LEAD_SEC: f32 = 0.45;

/// Upper bound (Quake units) on the velocity-projected crush corridor ahead of a fast mover.
pub const MOVER_MAX_LEAD_DIST: f32 = 96.0;

/// Default half-extents (Quake units) used when a `script_mover` entity has not yet reported a
/// valid world AABB.
const DEFAULT_MOVER_HALF_EXTENTS: Vec3 = Vec3::new(96.0, 56.0, 48.0);

/// Reach radius (Quake units) within which a bot can press `+activate` to mount a tank top MG.
pub const TANK_TOP_MG_MOUNT_RADIUS: f32 = 108.0;

/// Barrel heat fraction (`0.0..=1.0`) at which a tank top MG gunner pauses bursts.
pub const TANK_TOP_MG_HEAT_PAUSE: f32 = 0.80;

/// Barrel heat fraction (`0.0..=1.0`) below which a cooling tank top MG gunner resumes firing.
pub const TANK_TOP_MG_HEAT_RESUME: f32 = 0.42;

/// Cooldown (ms) after dismounting a tank top MG before the bot may re-mount.
pub const TANK_TOP_MG_DISMOUNT_COOLDOWN_MS: i32 = 4_000;

/// Distance (Quake units) within which a lift/tram is considered arrived at a station.
pub const RIDE_STATION_ARRIVE_RADIUS: f32 = 64.0;

/// Maximum mover speed (Quake units/sec) at which a bot boards or disembarks cleanly.
pub const RIDE_MAX_BOARD_SPEED: f32 = 24.0;

/// Interval (ms) before re-pressing a lift/tram call button if the mover still has not arrived.
pub const RIDE_CALL_RETRY_MS: i32 = 4_500;

/// Safety timeout (ms) before aborting a stalled lift/tram ride wait so bots never deadlock.
pub const RIDE_WAIT_TIMEOUT_MS: i32 = 20_000;

/// Reach distance (Quake units) for pressing a lift/tram call or in-cab start button.
const RIDE_BUTTON_ACTIVATE_RADIUS: f32 = 76.0;

/// Kinematic and geometric snapshot of a live Classic `script_mover` (tank, truck, tug, train,
/// boat, or lift).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScriptMoverKinematics {
    /// Current world-space center/origin in Z-up Quake units.
    pub origin: Vec3,
    /// Instantaneous linear velocity in Z-up Quake units/sec.
    pub velocity: Vec3,
    /// Hull heading yaw in degrees (`0 = +X`, `90 = +Y`).
    pub yaw_deg: f32,
    /// Local-space hull minimum bounds relative to [`Self::origin`].
    pub hull_mins: Vec3,
    /// Local-space hull maximum bounds relative to [`Self::origin`].
    pub hull_maxs: Vec3,
    /// Objective escort trigger radius in Quake units (e.g. `220.0`).
    pub escort_radius: f32,
}

impl ScriptMoverKinematics {
    /// Build mover kinematics from an entity's world-space `(absmin, absmax)` bounds, falling back
    /// to standard tank/truck dimensions if the AABB is empty or non-finite.
    #[must_use]
    pub fn from_world_aabb(
        origin: Vec3,
        velocity: Vec3,
        yaw_deg: f32,
        absmin: Vec3,
        absmax: Vec3,
        escort_radius: f32,
    ) -> Self {
        let valid_aabb = absmin.is_finite()
            && absmax.is_finite()
            && absmin.x < absmax.x
            && absmin.y < absmax.y
            && absmin.z < absmax.z;
        let (hull_mins, hull_maxs) = if valid_aabb {
            let half = (absmax - absmin) * 0.5;
            let clamped = Vec3::new(
                half.x.clamp(24.0, 220.0),
                half.y.clamp(24.0, 160.0),
                half.z.clamp(20.0, 160.0),
            );
            (-clamped, clamped)
        } else {
            (-DEFAULT_MOVER_HALF_EXTENTS, DEFAULT_MOVER_HALF_EXTENTS)
        };
        let radius = if escort_radius.is_finite() && escort_radius > 64.0 {
            escort_radius
        } else {
            DEFAULT_VEHICLE_ESCORT_RADIUS
        };
        Self {
            origin: if origin.is_finite() {
                origin
            } else {
                Vec3::ZERO
            },
            velocity: if velocity.is_finite() {
                velocity
            } else {
                Vec3::ZERO
            },
            yaw_deg: if yaw_deg.is_finite() { yaw_deg } else { 0.0 },
            hull_mins,
            hull_maxs,
            escort_radius: radius,
        }
    }

    /// Return `(center_xy, fwd_xy, left_xy, half_x, half_y, z_min, z_max)` in world Z-up space.
    #[must_use]
    fn hull_frame(&self) -> (Vec2, Vec2, Vec2, f32, f32, f32, f32) {
        let lo = self.hull_mins.min(self.hull_maxs);
        let hi = self.hull_mins.max(self.hull_maxs);
        let vel_xy = self.velocity.truncate();
        let fwd = if self.yaw_deg.is_finite() && (self.yaw_deg != 0.0 || vel_xy.length() < 8.0) {
            let (sin, cos) = self.yaw_deg.to_radians().sin_cos();
            Vec2::new(cos, sin)
        } else if vel_xy.length_squared() > 1e-4 {
            vel_xy.normalize()
        } else {
            Vec2::X
        };
        let left = fwd.perp();
        let local_center = (lo + hi) * 0.5;
        let center_xy = self.origin.truncate() + fwd * local_center.x + left * local_center.y;
        let half_x = ((hi.x - lo.x) * 0.5).max(20.0);
        let half_y = ((hi.y - lo.y) * 0.5).max(20.0);
        let z_min = self.origin.z + lo.z;
        let z_max = self.origin.z + hi.z;
        (center_xy, fwd, left, half_x, half_y, z_min, z_max)
    }

    /// Longitudinal travel speed projected onto the hull's forward axis (`> 0` forward, `< 0`
    /// reversing).
    #[inline]
    #[must_use]
    pub fn forward_speed(&self) -> f32 {
        let (_, fwd, _, _, _, _, _) = self.hull_frame();
        self.velocity.truncate().dot(fwd)
    }
}

/// Returns `true` when `pos` lies inside a `script_mover`'s hull footprint or velocity-projected
/// track crush zone.
#[must_use]
pub fn is_point_in_mover_crush_zone(pos: Vec3, mover: &ScriptMoverKinematics) -> bool {
    if !pos.is_finite() || !mover.origin.is_finite() {
        return false;
    }
    let (center_xy, fwd, left, half_x, half_y, z_min, z_max) = mover.hull_frame();
    if pos.z < z_min - 40.0 || pos.z > z_max + 24.0 {
        return false;
    }
    let rel = pos.truncate() - center_xy;
    let lx = rel.dot(fwd);
    let ly = rel.dot(left);

    let fwd_vel = mover.velocity.truncate().dot(fwd);
    let lead = (fwd_vel.abs() * MOVER_FORWARD_CRUSH_LEAD_SEC).min(MOVER_MAX_LEAD_DIST);

    let (back_ext, front_ext) = if fwd_vel > 12.0 {
        (
            half_x + MOVER_CRUSH_MARGIN,
            half_x + MOVER_CRUSH_MARGIN + lead,
        )
    } else if fwd_vel < -12.0 {
        (
            half_x + MOVER_CRUSH_MARGIN + lead,
            half_x + MOVER_CRUSH_MARGIN,
        )
    } else {
        // Stationary mover: keep a modest nose buffer so escorts never camp dead-center ahead
        // of the bumper right before the vehicle resumes moving.
        (
            half_x + MOVER_CRUSH_MARGIN,
            half_x + MOVER_CRUSH_MARGIN + 18.0,
        )
    };

    lx > -back_ext && lx < front_ext && ly.abs() < half_y + MOVER_CRUSH_MARGIN
}

/// Output of [`solve_script_mover_escort_pos`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EscortSlotPlan {
    /// World-space Z-up destination keeping the bot inside escort radius and clear of the tracks.
    pub target_pos: Vec3,
    /// `true` when `bot_origin` is currently within `mover.escort_radius`.
    pub in_escort_radius: bool,
    /// `true` when `bot_origin` is inside the crush zone and must urgently evade laterally/rear.
    pub urgent_evade: bool,
}

/// Compute a dynamic hull-offset escort position around a moving `script_mover` (tank, truck, or
/// tug) that keeps the bot inside `mover.escort_radius` while staying clear of the hull and track
/// crush corridor.
///
/// Multiple bots with distinct `slot_index` values fan out across rear-left, rear-right, rear, and
/// flank offsets instead of stacking on a single point. When `world` is provided, candidates are
/// checked against `MASK_PLAYERSOLID` geometry so bots avoid walls and drop-offs.
#[must_use]
pub fn solve_script_mover_escort_pos(
    bot_origin: Vec3,
    slot_index: usize,
    mover: &ScriptMoverKinematics,
    world: Option<&dyn CollisionWorld>,
) -> EscortSlotPlan {
    let in_crush = is_point_in_mover_crush_zone(bot_origin, mover);
    let in_escort_radius =
        bot_origin.is_finite() && bot_origin.distance(mover.origin) <= mover.escort_radius;

    let (center_xy, fwd, left, half_x, half_y, _, _) = mover.hull_frame();
    let fwd_vel = mover.velocity.truncate().dot(fwd);
    let reversing = fwd_vel < -12.0;

    // Safe offsets outside the crush envelope while remaining comfortably inside `escort_radius`.
    let safe_x = half_x + MOVER_CRUSH_MARGIN + 14.0;
    let safe_y = half_y + MOVER_CRUSH_MARGIN + 14.0;
    let max_r = (mover.escort_radius - 16.0).max(safe_y + 8.0);

    // Clamp a local `(lx, ly)` offset so it stays strictly inside `max_r` while preserving at least
    // one axis outside the hull crush envelope.
    let clamp_to_escort_ring = |lx: f32, ly: f32| -> Vec2 {
        let v = Vec2::new(lx, ly);
        let len = v.length();
        if len > max_r && len > 1e-3 {
            // Pull radial vector onto the escort circle, then verify it doesn't dip into hull.
            let scaled = v * (max_r / len);
            if scaled.x.abs() < half_x + MOVER_CRUSH_MARGIN
                && scaled.y.abs() < half_y + MOVER_CRUSH_MARGIN
            {
                // Push laterally out to safe flank distance, pulling x closer to 0 so length fits.
                let y_sign = if ly >= 0.0 { 1.0 } else { -1.0 };
                let clamped_y = safe_y.min(max_r);
                let rem_x = (max_r * max_r - clamped_y * clamped_y).max(0.0).sqrt();
                Vec2::new(lx.clamp(-rem_x, rem_x), y_sign * clamped_y)
            } else {
                scaled
            }
        } else {
            v
        }
    };

    // When moving forward or stationary, prefer rear & flanks; when reversing, shift to flanks and
    // front corners so the reversing rear tracks never run over the escort.
    let trail_sign = if reversing { 1.0 } else { -1.0 };
    let base_candidates: [Vec2; 5] = [
        clamp_to_escort_ring(trail_sign * safe_x * 0.92, safe_y * 0.85),
        clamp_to_escort_ring(trail_sign * safe_x * 0.92, -safe_y * 0.85),
        clamp_to_escort_ring(trail_sign * safe_x, 0.0),
        clamp_to_escort_ring(trail_sign * half_x * 0.35, safe_y),
        clamp_to_escort_ring(trail_sign * half_x * 0.35, -safe_y),
    ];

    let probe_z = if bot_origin.is_finite() {
        bot_origin
            .z
            .clamp(mover.origin.z - 64.0, mover.origin.z + 64.0)
    } else {
        mover.origin.z
    };

    let mut best_pos: Option<Vec3> = None;
    let mut best_score = f32::INFINITY;

    for i in 0..base_candidates.len() {
        let idx = (slot_index + i) % base_candidates.len();
        let local = base_candidates[idx];
        let world_xy = center_xy + fwd * local.x + left * local.y;
        let cand = Vec3::new(world_xy.x, world_xy.y, probe_z);

        if is_point_in_mover_crush_zone(cand, mover) {
            continue;
        }
        if let Some(col_world) = world
            && !escort_point_clear(col_world, cand)
        {
            continue;
        }

        // Strongly prefer the bot's deterministic spread slot unless currently evading crush
        // (during crush evasion, pick the closest safe exit immediately!).
        let dist = if bot_origin.is_finite() {
            bot_origin.truncate().distance(world_xy)
        } else {
            0.0
        };
        let slot_penalty = if in_crush { 0.0 } else { (i as f32) * 120.0 };
        let score = dist + slot_penalty;
        if score < best_score {
            best_score = score;
            best_pos = Some(cand);
        }
    }

    let target_pos = best_pos.unwrap_or_else(|| {
        // Fallback: lateral flank outside the hull on whichever side the bot is closer to.
        let side = if bot_origin.is_finite() && (bot_origin.truncate() - center_xy).dot(left) < 0.0
        {
            -1.0
        } else {
            1.0
        };
        let fallback_xy = center_xy + left * (side * safe_y);
        Vec3::new(fallback_xy.x, fallback_xy.y, probe_z)
    });

    EscortSlotPlan {
        target_pos,
        in_escort_radius,
        urgent_evade: in_crush,
    }
}

/// Quick hull & ground clearance check for an escort candidate point against static world geometry.
fn escort_point_clear(world: &dyn CollisionWorld, pos: Vec3) -> bool {
    let mins = Vec3::new(-16.0, -16.0, -24.0 + 18.0);
    let maxs = Vec3::new(16.0, 16.0, 40.0);
    let tr = world.box_trace(pos, pos, mins, maxs, 0, MASK_PLAYERSOLID);
    if tr.start_solid || tr.all_solid {
        return false;
    }
    let down = world.box_trace(
        pos + Vec3::new(0.0, 0.0, 16.0),
        pos - Vec3::new(0.0, 0.0, 96.0),
        Vec3::new(-16.0, -16.0, -24.0),
        Vec3::new(16.0, 16.0, 40.0),
        0,
        MASK_PLAYERSOLID,
    );
    !down.start_solid && down.fraction < 1.0
}

/// Geometric & arc parameters for a `script_mover` tank top MG (`MOUNT` goal).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TankMountSpec {
    /// World-space position of the tank MG mount point.
    pub mount_origin: Vec3,
    /// Current hull yaw of the moving `script_mover` tank in degrees.
    pub hull_yaw_deg: f32,
    /// Relative center yaw offset of the MG arc from `hull_yaw_deg` (usually `0.0`).
    pub arc_offset_yaw_deg: f32,
    /// Half horizontal firing arc in degrees (`57.5` for limited bow/pintle MG, `180.0` for 360°
    /// turret top MG).
    pub half_h_arc_deg: f32,
    /// Minimum pitch in degrees (negative looks up in id Tech 3).
    pub min_pitch_deg: f32,
    /// Maximum pitch in degrees (positive looks down in id Tech 3).
    pub max_pitch_deg: f32,
    /// Maximum distance (Quake units) from `mount_origin` to press `+activate`.
    pub mount_radius: f32,
}

impl Default for TankMountSpec {
    fn default() -> Self {
        Self {
            mount_origin: Vec3::ZERO,
            hull_yaw_deg: 0.0,
            arc_offset_yaw_deg: 0.0,
            half_h_arc_deg: DEFAULT_MG42_HALF_HARC_DEG,
            min_pitch_deg: -35.0,
            max_pitch_deg: 25.0,
            mount_radius: TANK_TOP_MG_MOUNT_RADIUS,
        }
    }
}

impl TankMountSpec {
    /// Resolve the world-space [`EmplacementArcParams`] for the tank's current hull yaw.
    #[inline]
    #[must_use]
    pub fn world_arc(&self) -> EmplacementArcParams {
        EmplacementArcParams {
            center_yaw_deg: normalize_deg_360(self.hull_yaw_deg + self.arc_offset_yaw_deg),
            half_h_arc_deg: self.half_h_arc_deg.clamp(5.0, 180.0),
            min_pitch_deg: self.min_pitch_deg,
            max_pitch_deg: self.max_pitch_deg,
        }
    }
}

/// Reason a bot dismounts a `script_mover` tank top MG.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TankMountDismountReason {
    TankDamaged,
    LowHealth,
    FlankedOutsideArc,
    VehicleAtDestination,
}

/// Per-tick observation supplied to [`TankMountController::step`].
#[derive(Debug, Clone, Copy)]
pub struct TankMountStepInput<'a> {
    pub now_ms: i32,
    pub dt_ms: u32,
    pub bot_origin: Vec3,
    pub eye_height: f32,
    pub is_mounted: bool,
    /// Current mounted MG barrel heat fraction (`0.0..=1.0`).
    pub barrel_heat: f32,
    /// Current bot health fraction (`0.0..=1.0`).
    pub health_fraction: f32,
    /// `true` when the tank itself is damaged/immobilized and needs Engineer repair.
    pub tank_damaged: bool,
    /// `true` when the tank has finished its track route.
    pub at_destination: bool,
    pub spec: TankMountSpec,
    /// Visible hostile world torso positions in Z-up Quake units.
    pub visible_enemies: &'a [Vec3],
    /// Direction from gunner toward a recent flanking attacker, if any.
    pub incoming_damage_dir: Option<Vec3>,
}

/// Per-tick command output produced by [`TankMountController::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TankMountStepOutput {
    /// When unmounted, the world position the bot should approach to mount.
    pub approach_pos: Option<Vec3>,
    /// Desired `[pitch_deg, yaw_deg]` view angles.
    pub aim_angles_deg: [f32; 2],
    /// `true` when the gunner should hold `+attack`.
    pub fire: bool,
    /// `true` when the bot should press `+activate` (to mount or dismount).
    pub press_activate: bool,
    /// Populated when the gunner intentionally dismounts this tick.
    pub dismount_reason: Option<TankMountDismountReason>,
    /// `true` while post-dismount cooldown suppresses immediate re-mounting.
    pub in_cooldown: bool,
}

/// Stateful controller for Classic `script_mover` tank top MG mounting, arc-bounded gunnery, and
/// barrel overheat discipline.
#[derive(Debug, Clone, Copy, Default)]
pub struct TankMountController {
    cooling_barrel: bool,
    scan_phase: f32,
    scan_dir: f32,
    activate_pulse: bool,
    dismount_cooldown_until_ms: i32,
}

impl TankMountController {
    /// Create a fresh tank top MG controller.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            cooling_barrel: false,
            scan_phase: 0.0,
            scan_dir: 1.0,
            activate_pulse: false,
            dismount_cooldown_until_ms: i32::MIN / 2,
        }
    }

    /// Reset transient heat, scan, and cooldown state (e.g. on respawn or map change).
    pub fn reset(&mut self) {
        self.cooling_barrel = false;
        self.scan_phase = 0.0;
        self.scan_dir = 1.0;
        self.activate_pulse = false;
        self.dismount_cooldown_until_ms = i32::MIN / 2;
    }

    /// Returns `true` while the barrel is cooling down under heat hysteresis.
    #[inline]
    #[must_use]
    pub const fn is_cooling(&self) -> bool {
        self.cooling_barrel
    }

    /// Advance one tick of tank top MG approach/mount or mounted gunnery.
    pub fn step(&mut self, input: &TankMountStepInput<'_>) -> TankMountStepOutput {
        let eye = input.bot_origin + Vec3::new(0.0, 0.0, input.eye_height);
        let arc = input.spec.world_arc();

        if !input.is_mounted {
            let in_cooldown = input.now_ms < self.dismount_cooldown_until_ms;
            let (pitch, yaw) = look_angles_to(eye, input.spec.mount_origin);
            let in_reach =
                input.bot_origin.distance(input.spec.mount_origin) <= input.spec.mount_radius;
            let press_activate = if !in_cooldown && !input.tank_damaged && in_reach {
                self.activate_pulse = !self.activate_pulse;
                self.activate_pulse
            } else {
                self.activate_pulse = false;
                false
            };
            return TankMountStepOutput {
                approach_pos: (!in_cooldown && !input.tank_damaged)
                    .then_some(input.spec.mount_origin),
                aim_angles_deg: [pitch, yaw],
                fire: false,
                press_activate,
                dismount_reason: None,
                in_cooldown,
            };
        }

        // Mounted survival & objective dismount checks.
        let dismount_reason = if input.tank_damaged {
            Some(TankMountDismountReason::TankDamaged)
        } else if input.at_destination {
            Some(TankMountDismountReason::VehicleAtDestination)
        } else if input.health_fraction < 0.25 {
            Some(TankMountDismountReason::LowHealth)
        } else if let Some(dmg_dir) = input.incoming_damage_dir
            && !arc.contains_direction(dmg_dir)
        {
            Some(TankMountDismountReason::FlankedOutsideArc)
        } else {
            None
        };

        if let Some(reason) = dismount_reason {
            self.dismount_cooldown_until_ms = input
                .now_ms
                .saturating_add(TANK_TOP_MG_DISMOUNT_COOLDOWN_MS);
            self.cooling_barrel = false;
            return TankMountStepOutput {
                approach_pos: None,
                aim_angles_deg: [0.0, arc.center_yaw_deg],
                fire: false,
                press_activate: true,
                dismount_reason: Some(reason),
                in_cooldown: true,
            };
        }

        // Overheat hysteresis so the tank MG never locks up.
        if input.barrel_heat >= TANK_TOP_MG_HEAT_PAUSE {
            self.cooling_barrel = true;
        } else if input.barrel_heat <= TANK_TOP_MG_HEAT_RESUME {
            self.cooling_barrel = false;
        }

        let mut best_target: Option<([f32; 2], f32)> = None;
        for &enemy_pos in input.visible_enemies {
            if !enemy_pos.is_finite() {
                continue;
            }
            let (pitch, yaw) = look_angles_to(eye, enemy_pos);
            if !arc.contains_angles(pitch, yaw) {
                continue;
            }
            let dist_sq = eye.distance_squared(enemy_pos);
            if best_target.is_none_or(|(_, prev_sq)| dist_sq < prev_sq) {
                best_target = Some(([pitch, yaw], dist_sq));
            }
        }

        if let Some((aim_angles_deg, _)) = best_target {
            return TankMountStepOutput {
                approach_pos: None,
                aim_angles_deg,
                fire: !self.cooling_barrel,
                press_activate: false,
                dismount_reason: None,
                in_cooldown: false,
            };
        }

        // Smooth arc sweep relative to the moving tank hull when no target is visible.
        if self.scan_dir == 0.0 {
            self.scan_dir = 1.0;
        }
        let dt_secs = (input.dt_ms as f32) * 0.001;
        self.scan_phase += self.scan_dir * dt_secs * 0.55;
        if self.scan_phase >= 1.0 {
            self.scan_phase = 1.0;
            self.scan_dir = -1.0;
        } else if self.scan_phase <= -1.0 {
            self.scan_phase = -1.0;
            self.scan_dir = 1.0;
        }
        let sweep_half = arc.half_h_arc_deg.min(60.0) * 0.8;
        let sweep_yaw = normalize_deg_360(arc.center_yaw_deg + self.scan_phase * sweep_half);

        TankMountStepOutput {
            approach_pos: None,
            aim_angles_deg: [0.0, sweep_yaw],
            fire: false,
            press_activate: false,
            dismount_reason: None,
            in_cooldown: false,
        }
    }
}

/// Phase of the wait-board-ride-disembark state machine for trams, trains, boats, and lifts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum RideMoverPhase {
    #[default]
    Idle,
    /// Mover is not at the boarding station: go press/shoot its paired `func_button`.
    CallingMover { called_at_ms: i32, press_count: u8 },
    /// Wait safely at the station edge until the mover arrives and slows below boarding speed.
    WaitingAtStation { wait_started_ms: i32 },
    /// Step onto the mover's ride deck.
    Boarding { started_ms: i32 },
    /// Stay centered on the moving deck (pressing in-cab start button if needed) until arrival.
    Riding {
        boarded_at_ms: i32,
        ride_button_pressed: bool,
    },
    /// Step cleanly off the mover onto the destination walkable polygon.
    Disembarking { started_ms: i32 },
    /// Successfully disembarked at destination.
    Completed,
    /// Aborted cleanly after mover became unavailable or wait timed out.
    Aborted,
}

/// Static route and station geometry for a rideable `script_mover` (tram, train, boat, or lift).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RideMoverSpec {
    /// World position of the mover when docked at the boarding station.
    pub board_station_pos: Vec3,
    /// Safe waiting position off the mover track/shaft near the boarding station.
    pub wait_pos: Vec3,
    /// World position of the mover when docked at the destination station.
    pub disembark_station_pos: Vec3,
    /// Walkable exit polygon point off the mover at the destination station.
    pub exit_walkable_pos: Vec3,
    /// Local offset on the mover's deck where the riding bot stands.
    pub ride_deck_offset: Vec3,
    /// Optional paired `func_button` to call the lift/tram to the boarding station.
    pub call_button_pos: Option<Vec3>,
    /// `true` when the call button is damage-triggered (shootable) rather than `+activate`.
    pub call_button_shootable: bool,
    /// Optional in-cab button pressed once boarded to launch the lift/tram.
    pub ride_button_pos: Option<Vec3>,
    /// Station arrival tolerance in Quake units.
    pub station_arrive_radius: f32,
    /// Maximum mover speed (Quake units/sec) allowed for boarding/disembarking.
    pub max_board_speed: f32,
    /// Maximum wait duration (ms) before aborting a stalled ride.
    pub wait_timeout_ms: i32,
}

impl RideMoverSpec {
    /// Construct a standard lift/tram ride spec with default arrival tolerances and timeout.
    #[must_use]
    pub const fn new(
        board_station_pos: Vec3,
        wait_pos: Vec3,
        disembark_station_pos: Vec3,
        exit_walkable_pos: Vec3,
    ) -> Self {
        Self {
            board_station_pos,
            wait_pos,
            disembark_station_pos,
            exit_walkable_pos,
            ride_deck_offset: Vec3::ZERO,
            call_button_pos: None,
            call_button_shootable: false,
            ride_button_pos: None,
            station_arrive_radius: RIDE_STATION_ARRIVE_RADIUS,
            max_board_speed: RIDE_MAX_BOARD_SPEED,
            wait_timeout_ms: RIDE_WAIT_TIMEOUT_MS,
        }
    }
}

/// Live world observation fed into [`RideMoverController::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RideMoverObservation {
    pub now_ms: i32,
    pub bot_origin: Vec3,
    pub mover_origin: Vec3,
    pub mover_velocity: Vec3,
    pub mover_yaw_deg: f32,
    /// `false` if the mover entity was destroyed or unlinked.
    pub mover_available: bool,
}

/// Per-tick steering and interaction directive emitted by [`RideMoverController::step`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RideMoverCommand {
    pub phase: RideMoverPhase,
    pub move_target: Option<Vec3>,
    pub aim_target: Option<Vec3>,
    pub press_activate: bool,
    pub fire_weapon: bool,
    /// `true` while legitimately waiting or riding so stuck-kill recovery pauses cleanly.
    pub pause_stuck_detection: bool,
    pub urgent_sprint: bool,
}

/// Wait-board-ride-disembark state machine for Classic W:ET trams, trains, boats, and lifts
/// (including calling a distant lift/tram via its paired `func_button` before boarding).
#[derive(Debug, Clone, Copy, Default)]
pub struct RideMoverController {
    spec: Option<RideMoverSpec>,
    phase: RideMoverPhase,
    activate_pulse: bool,
}

impl RideMoverController {
    /// Create an idle ride controller.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            spec: None,
            phase: RideMoverPhase::Idle,
            activate_pulse: false,
        }
    }

    /// Current ride state-machine phase.
    #[inline]
    #[must_use]
    pub const fn phase(&self) -> RideMoverPhase {
        self.phase
    }

    /// `true` while actively coordinating a mover ride (calling, waiting, boarding, riding, or
    /// disembarking).
    #[inline]
    #[must_use]
    pub const fn is_active(&self) -> bool {
        !matches!(
            self.phase,
            RideMoverPhase::Idle | RideMoverPhase::Completed | RideMoverPhase::Aborted
        )
    }

    /// Start a new ride along `spec`.
    pub fn begin(&mut self, spec: RideMoverSpec, now_ms: i32) {
        self.spec = Some(spec);
        self.activate_pulse = false;
        self.phase = RideMoverPhase::WaitingAtStation {
            wait_started_ms: now_ms,
        };
    }

    /// Cancel any active ride and return to [`RideMoverPhase::Idle`].
    pub fn reset(&mut self) {
        self.spec = None;
        self.phase = RideMoverPhase::Idle;
        self.activate_pulse = false;
    }

    /// Compute the world-space position of the ride deck anchor for `obs`.
    #[must_use]
    fn deck_world_pos(spec: &RideMoverSpec, obs: &RideMoverObservation) -> Vec3 {
        let (sin, cos) = obs.mover_yaw_deg.to_radians().sin_cos();
        let off = spec.ride_deck_offset;
        let rx = off.x * cos - off.y * sin;
        let ry = off.x * sin + off.y * cos;
        obs.mover_origin + Vec3::new(rx, ry, off.z)
    }

    /// Advance the ride state machine by one tick.
    pub fn step(&mut self, obs: &RideMoverObservation) -> RideMoverCommand {
        let Some(spec) = self.spec else {
            return RideMoverCommand {
                phase: self.phase,
                move_target: None,
                aim_target: None,
                press_activate: false,
                fire_weapon: false,
                pause_stuck_detection: false,
                urgent_sprint: false,
            };
        };

        if !obs.mover_available || !obs.mover_origin.is_finite() || !obs.bot_origin.is_finite() {
            self.phase = RideMoverPhase::Aborted;
            return RideMoverCommand {
                phase: self.phase,
                move_target: None,
                aim_target: None,
                press_activate: false,
                fire_weapon: false,
                pause_stuck_detection: false,
                urgent_sprint: false,
            };
        }

        let mover_speed = obs.mover_velocity.length();
        let arrive_r = spec.station_arrive_radius.max(24.0);
        let at_board_station = obs.mover_origin.distance(spec.board_station_pos) <= arrive_r
            && mover_speed <= spec.max_board_speed;
        let at_disembark_station = obs.mover_origin.distance(spec.disembark_station_pos)
            <= arrive_r
            && mover_speed <= spec.max_board_speed;
        let deck_pos = Self::deck_world_pos(&spec, obs);
        let on_deck = obs.bot_origin.truncate().distance(deck_pos.truncate()) <= 52.0
            && (obs.bot_origin.z - deck_pos.z).abs() <= 56.0;

        match self.phase {
            RideMoverPhase::Idle | RideMoverPhase::Completed | RideMoverPhase::Aborted => {
                RideMoverCommand {
                    phase: self.phase,
                    move_target: None,
                    aim_target: None,
                    press_activate: false,
                    fire_weapon: false,
                    pause_stuck_detection: false,
                    urgent_sprint: false,
                }
            }
            RideMoverPhase::WaitingAtStation { wait_started_ms } => {
                if at_board_station {
                    self.phase = RideMoverPhase::Boarding {
                        started_ms: obs.now_ms,
                    };
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: Some(deck_pos),
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: true,
                    };
                }
                if obs.now_ms.saturating_sub(wait_started_ms) >= spec.wait_timeout_ms {
                    self.phase = RideMoverPhase::Aborted;
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: None,
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: false,
                    };
                }
                // Mover is away and stopped: call it via its paired `func_button` if one exists.
                if spec.call_button_pos.is_some() && mover_speed <= spec.max_board_speed {
                    self.activate_pulse = false;
                    self.phase = RideMoverPhase::CallingMover {
                        called_at_ms: i32::MIN / 2,
                        press_count: 0,
                    };
                    return self.step(obs);
                }
                RideMoverCommand {
                    phase: self.phase,
                    move_target: Some(spec.wait_pos),
                    aim_target: Some(obs.mover_origin),
                    press_activate: false,
                    fire_weapon: false,
                    pause_stuck_detection: true,
                    urgent_sprint: false,
                }
            }
            RideMoverPhase::CallingMover {
                called_at_ms,
                press_count,
            } => {
                if at_board_station {
                    self.phase = RideMoverPhase::Boarding {
                        started_ms: obs.now_ms,
                    };
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: Some(deck_pos),
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: true,
                    };
                }
                // If the mover started moving toward us after pressing the button, step back to
                // `wait_pos` and wait for docking.
                if press_count > 0 && mover_speed > spec.max_board_speed {
                    self.phase = RideMoverPhase::WaitingAtStation {
                        wait_started_ms: obs.now_ms,
                    };
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: Some(spec.wait_pos),
                        aim_target: Some(obs.mover_origin),
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: true,
                        urgent_sprint: false,
                    };
                }
                let Some(btn_pos) = spec.call_button_pos else {
                    self.phase = RideMoverPhase::WaitingAtStation {
                        wait_started_ms: obs.now_ms,
                    };
                    return self.step(obs);
                };
                if press_count >= 3 && obs.now_ms.saturating_sub(called_at_ms) >= RIDE_CALL_RETRY_MS
                {
                    self.phase = RideMoverPhase::Aborted;
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: None,
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: false,
                    };
                }
                let dist = obs.bot_origin.distance(btn_pos);
                let in_reach = if spec.call_button_shootable {
                    dist <= 220.0
                } else {
                    dist <= RIDE_BUTTON_ACTIVATE_RADIUS
                };
                let ready_to_press = press_count == 0
                    || obs.now_ms.saturating_sub(called_at_ms) >= RIDE_CALL_RETRY_MS;
                let mut press_activate = false;
                let mut fire_weapon = false;
                if in_reach && ready_to_press {
                    if spec.call_button_shootable {
                        fire_weapon = true;
                        self.phase = RideMoverPhase::CallingMover {
                            called_at_ms: obs.now_ms,
                            press_count: press_count.saturating_add(1),
                        };
                    } else {
                        self.activate_pulse = !self.activate_pulse;
                        press_activate = self.activate_pulse;
                        if press_activate {
                            self.phase = RideMoverPhase::CallingMover {
                                called_at_ms: obs.now_ms,
                                press_count: press_count.saturating_add(1),
                            };
                        }
                    }
                }
                RideMoverCommand {
                    phase: self.phase,
                    move_target: Some(if in_reach && press_count > 0 {
                        spec.wait_pos
                    } else {
                        btn_pos
                    }),
                    aim_target: Some(btn_pos),
                    press_activate,
                    fire_weapon,
                    pause_stuck_detection: in_reach,
                    urgent_sprint: false,
                }
            }
            RideMoverPhase::Boarding { started_ms } => {
                if on_deck {
                    self.activate_pulse = false;
                    self.phase = RideMoverPhase::Riding {
                        boarded_at_ms: obs.now_ms,
                        ride_button_pressed: false,
                    };
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: Some(deck_pos),
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: true,
                        urgent_sprint: false,
                    };
                }
                // Mover pulled away before we got on board: step back and wait/re-call.
                if !at_board_station
                    && obs.mover_origin.distance(spec.board_station_pos) > arrive_r * 1.6
                {
                    self.phase = RideMoverPhase::WaitingAtStation {
                        wait_started_ms: obs.now_ms,
                    };
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: Some(spec.wait_pos),
                        aim_target: Some(obs.mover_origin),
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: true,
                        urgent_sprint: false,
                    };
                }
                if obs.now_ms.saturating_sub(started_ms) >= 6_000 {
                    self.phase = RideMoverPhase::Aborted;
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: None,
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: false,
                    };
                }
                RideMoverCommand {
                    phase: self.phase,
                    move_target: Some(deck_pos),
                    aim_target: None,
                    press_activate: false,
                    fire_weapon: false,
                    pause_stuck_detection: false,
                    urgent_sprint: true,
                }
            }
            RideMoverPhase::Riding {
                boarded_at_ms,
                ride_button_pressed,
            } => {
                if at_disembark_station {
                    self.phase = RideMoverPhase::Disembarking {
                        started_ms: obs.now_ms,
                    };
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: Some(spec.exit_walkable_pos),
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: true,
                    };
                }
                // Optional in-cab button press to trigger departure when boarded.
                if !ride_button_pressed
                    && mover_speed <= spec.max_board_speed
                    && let Some(cab_btn) = spec.ride_button_pos
                {
                    let in_reach = obs.bot_origin.distance(cab_btn) <= RIDE_BUTTON_ACTIVATE_RADIUS;
                    let mut press = false;
                    if in_reach {
                        self.activate_pulse = !self.activate_pulse;
                        press = self.activate_pulse;
                        if press {
                            self.phase = RideMoverPhase::Riding {
                                boarded_at_ms,
                                ride_button_pressed: true,
                            };
                        }
                    }
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: Some(cab_btn),
                        aim_target: Some(cab_btn),
                        press_activate: press,
                        fire_weapon: false,
                        pause_stuck_detection: true,
                        urgent_sprint: false,
                    };
                }
                if obs.now_ms.saturating_sub(boarded_at_ms) >= spec.wait_timeout_ms * 2 {
                    self.phase = RideMoverPhase::Aborted;
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: None,
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: false,
                    };
                }
                // Keep centered on the moving deck while suppressing stuck recovery.
                RideMoverCommand {
                    phase: self.phase,
                    move_target: Some(deck_pos),
                    aim_target: Some(spec.exit_walkable_pos),
                    press_activate: false,
                    fire_weapon: false,
                    pause_stuck_detection: true,
                    urgent_sprint: false,
                }
            }
            RideMoverPhase::Disembarking { started_ms } => {
                if obs
                    .bot_origin
                    .truncate()
                    .distance(spec.exit_walkable_pos.truncate())
                    <= 44.0
                    && (obs.bot_origin.z - spec.exit_walkable_pos.z).abs() <= 64.0
                {
                    self.phase = RideMoverPhase::Completed;
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: None,
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: false,
                    };
                }
                if obs.now_ms.saturating_sub(started_ms) >= 6_000 {
                    self.phase = RideMoverPhase::Aborted;
                    return RideMoverCommand {
                        phase: self.phase,
                        move_target: None,
                        aim_target: None,
                        press_activate: false,
                        fire_weapon: false,
                        pause_stuck_detection: false,
                        urgent_sprint: false,
                    };
                }
                RideMoverCommand {
                    phase: self.phase,
                    move_target: Some(spec.exit_walkable_pos),
                    aim_target: None,
                    press_activate: false,
                    fire_weapon: false,
                    pause_stuck_detection: false,
                    urgent_sprint: true,
                }
            }
        }
    }
}

/// Shortest angular alignment helper used by mounted/switch controllers.
#[inline]
#[must_use]
pub fn within_aim_tolerance(
    current_pitch: f32,
    current_yaw: f32,
    target_pitch: f32,
    target_yaw: f32,
    tol_deg: f32,
) -> bool {
    (target_pitch - current_pitch).abs() <= tol_deg
        && shortest_deg_delta(current_yaw, target_yaw).abs() <= tol_deg
}
