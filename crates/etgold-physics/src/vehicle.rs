//! Deterministic multi-crew drivable vehicle simulation (`bg_vmove`, issue #58 / plan §7b).
//!
//! Runs in native id Tech 3 **right-handed Z-up `f32`** Quake units against [`CollisionWorld`] at
//! the fixed Native step (`pmove_msec = 8`) so server authority and client prediction stay
//! bit-identical without touching [`crate::pmove`] (`bg_pmove`).
//!
//! Initial Native-only archetypes:
//! - [`VehicleType::Tank`]: 2 seats — Driver/Main Gunner (seat 0, enclosed) + Top-Mounted MG
//!   Gunner (seat 1, exposed on the turret roof).
//! - [`VehicleType::TransportTruck`]: 7 seats — Driver (seat 0) + 6 passengers seated in the open
//!   rear cargo bed (seats 1..=6, exposed, able to look around and fire personal weapons).

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::clipmap::angle_vectors;
use crate::collision_world::CollisionWorld;
use crate::contents::{MASK_PLAYERSOLID, MASK_SOLID};
use crate::slide::pm_clip_velocity;
use crate::wet_move::{STAND_MAXS, STAND_MINS};

/// Maximum seats supported by any ETGold Native vehicle archetype (packed into 8-slot wire maps).
pub const MAX_VEHICLE_SEATS: usize = 8;

/// Default fixed simulation sub-step in milliseconds (`pmove_msec = 8`, 125 Hz).
pub const DEFAULT_VMOVE_MSEC: i32 = 8;

/// Maximum simulation sub-steps processed in a single [`vmove`] call to bound stall catch-up.
const MAX_VMOVE_STEPS_PER_CMD: i32 = 32;

/// Minimum terrain normal Z considered driveable without sliding back (~53 degrees).
const MIN_DRIVEABLE_NORMAL_Z: f32 = 0.60;

/// Overclip factor matching id Tech 3 slide-clip (`OVERCLIP = 1.001`).
const VEHICLE_OVERCLIP: f32 = 1.001;

/// Supported Native-mode drivable vehicle archetypes (plan §7b.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum VehicleType {
    /// Tracked two-seat main battle tank: Driver/Main Gunner + Top-Mounted MG Gunner.
    #[default]
    Tank = 1,
    /// Wheeled troop transport truck: 1 Driver + 6 rear-bed passengers.
    TransportTruck = 2,
}

impl VehicleType {
    /// Canonical FGD / map-entity `vehicle_type` string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tank => "tank",
            Self::TransportTruck => "transport_truck",
        }
    }

    /// Parse a map-entity `vehicle_type` string (case-insensitive).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.eq_ignore_ascii_case("tank") {
            Some(Self::Tank)
        } else if trimmed.eq_ignore_ascii_case("transport_truck")
            || trimmed.eq_ignore_ascii_case("truck")
        {
            Some(Self::TransportTruck)
        } else {
            None
        }
    }

    /// Wire `modelindex` / archetype byte (`1 = Tank`, `2 = TransportTruck`).
    #[must_use]
    pub const fn to_wire_u8(self) -> u8 {
        self as u8
    }

    /// Decode a wire archetype byte (`1 = Tank`, `2 = TransportTruck`).
    #[must_use]
    pub const fn from_wire_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Tank),
            2 => Some(Self::TransportTruck),
            _ => None,
        }
    }

    /// Static specification table for this vehicle archetype.
    #[must_use]
    pub const fn spec(self) -> &'static VehicleSpec {
        vehicle_spec(self)
    }
}

/// Functional role of an individual seat inside a vehicle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SeatRole {
    /// Drives the vehicle chassis only (e.g. Transport Truck cab driver).
    Driver,
    /// Drives the vehicle chassis and operates the primary turret/cannon (Tank seat 0).
    DriverGunner,
    /// Operates an independent secondary mounted weapon (Tank top MG seat 1).
    Gunner,
    /// Rides in the vehicle and may look around / fire personal weapons (Truck rear bed).
    Passenger,
}

impl SeatRole {
    /// Returns `true` if this seat controls chassis throttle and steering.
    #[must_use]
    pub const fn is_driver(self) -> bool {
        matches!(self, Self::Driver | Self::DriverGunner)
    }

    /// Returns `true` if this seat operates a vehicle-mounted weapon.
    #[must_use]
    pub const fn is_vehicle_gunner(self) -> bool {
        matches!(self, Self::DriverGunner | Self::Gunner)
    }
}

/// Static configuration for one seat slot inside a [`VehicleSpec`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeatSpec {
    /// Zero-based seat slot index (`0..MAX_VEHICLE_SEATS`).
    pub index: u8,
    /// Human-readable label shown in the vehicle HUD (e.g. `"Driver / Cannon"`, `"Top MG"`).
    pub label: &'static str,
    /// Seat role governing input routing and weapon control.
    pub role: SeatRole,
    /// glTF / MD3 attachment tag name (`tag_seat_*`) used to derive world transforms.
    pub tag_name: &'static str,
    /// Anchor offset in vehicle local Z-up coordinates (`+X` forward, `+Y` left, `+Z` up).
    pub local_offset: Vec3,
    /// First-person eye offset relative to the seat anchor (Z-up).
    pub eye_offset: Vec3,
    /// `true` if the occupant is externally visible and targetable by enemy fire (and must be
    /// replicated whenever the vehicle passes LOS filtering).
    pub exposed: bool,
    /// `true` if the occupant rotates with the tank's main turret yaw instead of the hull only.
    pub attached_to_turret: bool,
    /// `true` if the occupant can fire their personal infantry weapons while seated.
    pub can_fire_personal_weapon: bool,
    /// Minimum pitch in id Tech 3 degrees (negative = looking/aiming UP).
    pub pitch_min_deg: f32,
    /// Maximum pitch in id Tech 3 degrees (positive = looking/aiming DOWN).
    pub pitch_max_deg: f32,
    /// Preferred disembark offset in vehicle local Z-up coordinates.
    pub exit_local_offset: Vec3,
}

/// Static handling, weapon, collision, and seat specification for a [`VehicleType`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleSpec {
    /// Archetype discriminator.
    pub vehicle_type: VehicleType,
    /// Display name for HUD and kill feed.
    pub display_name: &'static str,
    /// Original LOD0 glTF 2.0 `.glb` VFS path.
    pub model_path: &'static str,
    /// Original LOD1 glTF 2.0 `.glb` VFS path for distant rendering / 2012 `Low` tier.
    pub lod1_model_path: &'static str,
    /// Local collision hull minimum in Z-up Quake units (`+X` forward, `+Y` left, `+Z` up).
    pub hull_mins: Vec3,
    /// Local collision hull maximum in Z-up Quake units.
    pub hull_maxs: Vec3,
    /// Maximum hull hit points.
    pub max_health: i32,
    /// Maximum forward speed (Quake units/sec).
    pub max_forward_speed: f32,
    /// Maximum reverse speed (Quake units/sec).
    pub max_reverse_speed: f32,
    /// Forward/reverse throttle acceleration (Quake units/sec²).
    pub acceleration: f32,
    /// Active braking deceleration (Quake units/sec²).
    pub brake_decel: f32,
    /// Passive rolling drag decay (1/sec).
    pub rolling_drag: f32,
    /// Lateral grip decay (1/sec) removing sideways skid velocity.
    pub lateral_grip: f32,
    /// `true` for tracked neutral-steer vehicles (Tank); `false` for wheeled Ackermann steering.
    pub tracked: bool,
    /// Maximum hull turn rate (degrees/sec).
    pub turn_rate_deg_per_sec: f32,
    /// Maximum visual front-wheel steering deflection (degrees).
    pub max_steer_angle_deg: f32,
    /// Wheel / drive-sprocket radius (Quake units) for visual rotation animation.
    pub wheel_radius: f32,
    /// Maximum step/curb climb height during hull movement (Quake units).
    pub step_height: f32,
    /// Main turret slew rate (degrees/sec; `0.0` if no main turret).
    pub turret_slew_deg_per_sec: f32,
    /// Main turret pivot offset in local hull Z-up coordinates.
    pub turret_pivot_local: Vec3,
    /// Main cannon muzzle offset relative to [`Self::turret_pivot_local`] along turret forward.
    pub cannon_muzzle_offset: Vec3,
    /// Main cannon reload cooldown in milliseconds (`0` if no cannon).
    pub main_cannon_reload_ms: i32,
    /// Direct hit + peak splash damage for the main cannon shell.
    pub main_cannon_damage: i32,
    /// Main cannon explosive splash radius in Quake units.
    pub main_cannon_splash_radius: f32,
    /// Main cannon shell travel speed in Quake units/sec.
    pub main_cannon_speed: f32,
    /// Top-mounted MG pivot offset relative to [`Self::turret_pivot_local`].
    pub top_mg_pivot_offset: Vec3,
    /// Top-mounted MG fire interval in milliseconds (`0` if no top MG).
    pub top_mg_fire_interval_ms: i32,
    /// Top-mounted MG per-bullet hitscan damage.
    pub top_mg_damage: i32,
    /// Heat added per top-MG shot (`0..=255` overheat scale).
    pub top_mg_heat_per_shot: u8,
    /// Heat cooled per second on the top MG.
    pub top_mg_cool_per_sec: f32,
    /// Default respawn delay in milliseconds after destruction.
    pub default_respawn_ms: i32,
    /// Fixed list of seat specifications (`0..seats.len()`).
    pub seats: &'static [SeatSpec],
}

/// Tank seat table (2 seats: Driver/Main Gunner + exposed Top-Mounted MG Gunner).
const TANK_SEATS: [SeatSpec; 2] = [
    SeatSpec {
        index: 0,
        label: "Driver / Cannon",
        role: SeatRole::DriverGunner,
        tag_name: "tag_seat_driver",
        local_offset: Vec3::new(0.0, 0.0, 68.0),
        // Turret-mounted gunner periscope/optic eye placed just above and ahead of the Churchill
        // mantlet so 1P view never clips inside the turret mesh.
        eye_offset: Vec3::new(42.0, 0.0, 38.0),
        exposed: false,
        attached_to_turret: true,
        can_fire_personal_weapon: false,
        pitch_min_deg: -22.0,
        pitch_max_deg: 12.0,
        exit_local_offset: Vec3::new(0.0, -96.0, 12.0),
    },
    SeatSpec {
        index: 1,
        label: "Top MG",
        role: SeatRole::Gunner,
        tag_name: "tag_seat_top_mg",
        local_offset: Vec3::new(-10.0, 16.0, 96.0),
        eye_offset: Vec3::new(8.0, 0.0, 32.0),
        exposed: true,
        attached_to_turret: true,
        can_fire_personal_weapon: false,
        pitch_min_deg: -55.0,
        pitch_max_deg: 18.0,
        exit_local_offset: Vec3::new(0.0, 96.0, 12.0),
    },
];

/// Transport Truck seat table (1 Driver + 6 rear cargo-bed passengers along left/right benches).
const TRUCK_SEATS: [SeatSpec; 7] = [
    SeatSpec {
        index: 0,
        label: "Driver",
        role: SeatRole::Driver,
        tag_name: "tag_seat_driver",
        local_offset: Vec3::new(48.0, 16.0, 38.0),
        eye_offset: Vec3::new(0.0, 0.0, 26.0),
        exposed: true,
        attached_to_turret: false,
        can_fire_personal_weapon: false,
        pitch_min_deg: -35.0,
        pitch_max_deg: 35.0,
        exit_local_offset: Vec3::new(48.0, 82.0, 12.0),
    },
    SeatSpec {
        index: 1,
        label: "Bed L1",
        role: SeatRole::Passenger,
        tag_name: "tag_seat_pass_1",
        local_offset: Vec3::new(-10.0, 22.0, 38.0),
        eye_offset: Vec3::new(0.0, 0.0, 28.0),
        exposed: true,
        attached_to_turret: false,
        can_fire_personal_weapon: true,
        pitch_min_deg: -75.0,
        pitch_max_deg: 65.0,
        exit_local_offset: Vec3::new(-144.0, 20.0, 12.0),
    },
    SeatSpec {
        index: 2,
        label: "Bed R1",
        role: SeatRole::Passenger,
        tag_name: "tag_seat_pass_2",
        local_offset: Vec3::new(-10.0, -22.0, 38.0),
        eye_offset: Vec3::new(0.0, 0.0, 28.0),
        exposed: true,
        attached_to_turret: false,
        can_fire_personal_weapon: true,
        pitch_min_deg: -75.0,
        pitch_max_deg: 65.0,
        exit_local_offset: Vec3::new(-144.0, -20.0, 12.0),
    },
    SeatSpec {
        index: 3,
        label: "Bed L2",
        role: SeatRole::Passenger,
        tag_name: "tag_seat_pass_3",
        local_offset: Vec3::new(-48.0, 22.0, 38.0),
        eye_offset: Vec3::new(0.0, 0.0, 28.0),
        exposed: true,
        attached_to_turret: false,
        can_fire_personal_weapon: true,
        pitch_min_deg: -75.0,
        pitch_max_deg: 65.0,
        exit_local_offset: Vec3::new(-144.0, 20.0, 12.0),
    },
    SeatSpec {
        index: 4,
        label: "Bed R2",
        role: SeatRole::Passenger,
        tag_name: "tag_seat_pass_4",
        local_offset: Vec3::new(-48.0, -22.0, 38.0),
        eye_offset: Vec3::new(0.0, 0.0, 28.0),
        exposed: true,
        attached_to_turret: false,
        can_fire_personal_weapon: true,
        pitch_min_deg: -75.0,
        pitch_max_deg: 65.0,
        exit_local_offset: Vec3::new(-144.0, -20.0, 12.0),
    },
    SeatSpec {
        index: 5,
        label: "Bed L3",
        role: SeatRole::Passenger,
        tag_name: "tag_seat_pass_5",
        local_offset: Vec3::new(-86.0, 22.0, 38.0),
        eye_offset: Vec3::new(0.0, 0.0, 28.0),
        exposed: true,
        attached_to_turret: false,
        can_fire_personal_weapon: true,
        pitch_min_deg: -75.0,
        pitch_max_deg: 65.0,
        exit_local_offset: Vec3::new(-144.0, 20.0, 12.0),
    },
    SeatSpec {
        index: 6,
        label: "Bed R3",
        role: SeatRole::Passenger,
        tag_name: "tag_seat_pass_6",
        local_offset: Vec3::new(-86.0, -22.0, 38.0),
        eye_offset: Vec3::new(0.0, 0.0, 28.0),
        exposed: true,
        attached_to_turret: false,
        can_fire_personal_weapon: true,
        pitch_min_deg: -75.0,
        pitch_max_deg: 65.0,
        exit_local_offset: Vec3::new(-144.0, -20.0, 12.0),
    },
];

/// Static specification for [`VehicleType::Tank`].
pub const TANK_SPEC: VehicleSpec = VehicleSpec {
    vehicle_type: VehicleType::Tank,
    display_name: "Battle Tank",
    model_path: "models/vehicles/tank_lod0.glb",
    lod1_model_path: "models/vehicles/tank_lod1.glb",
    hull_mins: Vec3::new(-96.0, -56.0, 0.0),
    hull_maxs: Vec3::new(96.0, 56.0, 68.0),
    max_health: 600,
    max_forward_speed: 260.0,
    max_reverse_speed: 110.0,
    acceleration: 215.0,
    brake_decel: 340.0,
    rolling_drag: 1.8,
    lateral_grip: 9.0,
    tracked: true,
    turn_rate_deg_per_sec: 54.0,
    max_steer_angle_deg: 0.0,
    wheel_radius: 18.0,
    step_height: 28.0,
    turret_slew_deg_per_sec: 75.0,
    turret_pivot_local: Vec3::new(-6.0, 0.0, 66.0),
    cannon_muzzle_offset: Vec3::new(124.0, 0.0, 8.0),
    main_cannon_reload_ms: 3500,
    main_cannon_damage: 220,
    main_cannon_splash_radius: 256.0,
    main_cannon_speed: 2400.0,
    top_mg_pivot_offset: Vec3::new(-12.0, 0.0, 30.0),
    top_mg_fire_interval_ms: 95,
    top_mg_damage: 20,
    top_mg_heat_per_shot: 12,
    top_mg_cool_per_sec: 65.0,
    default_respawn_ms: 30_000,
    seats: &TANK_SEATS,
};

/// Static specification for [`VehicleType::TransportTruck`].
pub const TRANSPORT_TRUCK_SPEC: VehicleSpec = VehicleSpec {
    vehicle_type: VehicleType::TransportTruck,
    display_name: "Transport Truck",
    model_path: "models/vehicles/transport_truck_lod0.glb",
    lod1_model_path: "models/vehicles/transport_truck_lod1.glb",
    hull_mins: Vec3::new(-108.0, -44.0, 0.0),
    hull_maxs: Vec3::new(108.0, 44.0, 76.0),
    max_health: 300,
    max_forward_speed: 420.0,
    max_reverse_speed: 140.0,
    acceleration: 270.0,
    brake_decel: 420.0,
    rolling_drag: 1.35,
    lateral_grip: 7.5,
    tracked: false,
    turn_rate_deg_per_sec: 68.0,
    max_steer_angle_deg: 32.0,
    wheel_radius: 20.0,
    step_height: 24.0,
    turret_slew_deg_per_sec: 0.0,
    turret_pivot_local: Vec3::ZERO,
    cannon_muzzle_offset: Vec3::ZERO,
    main_cannon_reload_ms: 0,
    main_cannon_damage: 0,
    main_cannon_splash_radius: 0.0,
    main_cannon_speed: 0.0,
    top_mg_pivot_offset: Vec3::ZERO,
    top_mg_fire_interval_ms: 0,
    top_mg_damage: 0,
    top_mg_heat_per_shot: 0,
    top_mg_cool_per_sec: 0.0,
    default_respawn_ms: 25_000,
    seats: &TRUCK_SEATS,
};

/// Return the static [`VehicleSpec`] for `vehicle_type`.
#[must_use]
pub const fn vehicle_spec(vehicle_type: VehicleType) -> &'static VehicleSpec {
    match vehicle_type {
        VehicleType::Tank => &TANK_SPEC,
        VehicleType::TransportTruck => &TRANSPORT_TRUCK_SPEC,
    }
}

/// Deterministic vehicle kinematic state stepped by [`vmove`] on both server and client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VehicleMoveState {
    /// Archetype driving handling, dimensions, and turret limits.
    pub vehicle_type: VehicleType,
    /// Last simulated timestamp in server milliseconds.
    pub command_time: i32,
    /// Hull origin in native Z-up Quake units.
    pub origin: Vec3,
    /// Hull linear velocity in native Z-up Quake units/sec.
    pub velocity: Vec3,
    /// Hull Euler angles `[pitch, yaw, roll]` in degrees (id Tech 3 convention).
    pub hull_angles: Vec3,
    /// Main turret world yaw in degrees (Tank).
    pub turret_yaw: f32,
    /// Main cannon elevation pitch in id Tech 3 degrees (negative = up; Tank).
    pub turret_pitch: f32,
    /// Top-mounted MG world yaw in degrees (Tank).
    pub top_mg_yaw: f32,
    /// Top-mounted MG pitch in id Tech 3 degrees (negative = up; Tank).
    pub top_mg_pitch: f32,
    /// Accumulated wheel/tread rotation phase in degrees.
    pub wheel_spin_deg: f32,
    /// Current front-wheel visual steering angle in degrees (wheeled vehicles).
    pub steer_angle_deg: f32,
    /// `true` when at least one suspension probe contacts driveable ground.
    pub grounded: bool,
    /// Blended terrain/surface normal under the hull.
    pub ground_normal: Vec3,
    /// `true` once hull health reaches `0` (coasts to a stop as a wreck).
    pub destroyed: bool,
}

impl VehicleMoveState {
    /// Construct a fresh stationary vehicle at `origin` facing `yaw_deg`.
    #[must_use]
    pub fn spawn(vehicle_type: VehicleType, origin: Vec3, yaw_deg: f32, command_time: i32) -> Self {
        let yaw = normalize_deg_360(yaw_deg);
        Self {
            vehicle_type,
            command_time,
            origin,
            velocity: Vec3::ZERO,
            hull_angles: Vec3::new(0.0, yaw, 0.0),
            turret_yaw: yaw,
            turret_pitch: 0.0,
            top_mg_yaw: yaw,
            top_mg_pitch: 0.0,
            wheel_spin_deg: 0.0,
            steer_angle_deg: 0.0,
            grounded: false,
            ground_normal: Vec3::Z,
            destroyed: false,
        }
    }

    /// Return the static [`VehicleSpec`] for this state.
    #[must_use]
    pub const fn spec(&self) -> &'static VehicleSpec {
        vehicle_spec(self.vehicle_type)
    }

    /// Signed forward speed along the hull's horizontal forward axis (Quake units/sec).
    #[must_use]
    pub fn forward_speed(&self) -> f32 {
        let (fwd, _, _) = angle_vectors(Vec3::new(0.0, self.hull_angles.y, 0.0));
        self.velocity.dot(fwd)
    }
}

/// Per-command driver and gunner inputs consumed by [`vmove`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct VehicleMoveInput {
    /// Target timestamp in server milliseconds (`usercmd_t.serverTime`).
    pub server_time: i32,
    /// Forward/reverse throttle (`-127..=127`).
    pub forward_move: i8,
    /// Steering input (`-127..=127`; positive = steer right, negative = steer left).
    pub right_move: i8,
    /// Handbrake input (`< 0` or `> 0` engages braking on some bindings; `< 0` = brake).
    pub up_move: i8,
    /// Driver desired aim `[pitch, yaw, roll]` in degrees (drives main turret on Tank).
    pub driver_aim_angles: Vec3,
    /// `true` when seat 0 (driver) is occupied.
    pub has_driver: bool,
    /// Optional top-gunner desired aim `[pitch, yaw, roll]` in degrees (Tank seat 1).
    pub top_gunner_aim_angles: Option<Vec3>,
}

/// Configuration for [`vmove`], pinned to Native `pmove_msec = 8` by default.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VmoveConfig {
    /// Fixed sub-step duration in milliseconds (`8` = 125 Hz, matching Native `pmove_fixed 1`).
    pub pmove_msec: i32,
    /// Downward gravity acceleration in Quake units/sec² (`800.0`).
    pub gravity: f32,
}

impl Default for VmoveConfig {
    fn default() -> Self {
        Self {
            pmove_msec: DEFAULT_VMOVE_MSEC,
            gravity: 800.0,
        }
    }
}

/// World-space seat pose returned by [`vehicle_seat_world_transform`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeatWorldPose {
    /// World Z-up seat anchor position (used for seated player origin / hitbox).
    pub origin: Vec3,
    /// World Z-up first-person camera eye position.
    pub eye_origin: Vec3,
    /// World orientation `[pitch, yaw, roll]` degrees for the seat base.
    pub angles_deg: Vec3,
}

/// Normalize an angle in degrees to `[0.0, 360.0)`.
#[must_use]
pub fn normalize_deg_360(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let m = deg % 360.0;
    if m < 0.0 { m + 360.0 } else { m }
}

/// Shortest signed angular difference `target - current` in `(-180.0, 180.0]`.
#[must_use]
pub fn shortest_deg_delta(current: f32, target: f32) -> f32 {
    let mut d = (target - current) % 360.0;
    if d > 180.0 {
        d -= 360.0;
    } else if d <= -180.0 {
        d += 360.0;
    }
    d
}

/// Move `current` toward `target` by at most `max_step_deg` along the shortest angular arc.
#[must_use]
pub fn approach_angle_deg(current: f32, target: f32, max_step_deg: f32) -> f32 {
    let delta = shortest_deg_delta(current, target);
    let step = delta.clamp(-max_step_deg.abs(), max_step_deg.abs());
    normalize_deg_360(current + step)
}

/// Transform a local point `(forward, left, up)` in vehicle hull space into world Z-up space.
#[must_use]
pub fn vehicle_local_to_world(hull_origin: Vec3, hull_angles_deg: Vec3, local: Vec3) -> Vec3 {
    let (forward, right, up) = angle_vectors(hull_angles_deg);
    let left = -right;
    hull_origin + forward * local.x + left * local.y + up * local.z
}

/// Compute a conservative world-space AABB `(mins, maxs)` enclosing a rotated vehicle hull.
#[must_use]
pub fn vehicle_world_bounds(state: &VehicleMoveState) -> (Vec3, Vec3) {
    let spec = state.spec();
    let (forward, right, up) = angle_vectors(state.hull_angles);
    let left = -right;
    let corners = [
        Vec3::new(spec.hull_mins.x, spec.hull_mins.y, spec.hull_mins.z),
        Vec3::new(spec.hull_maxs.x, spec.hull_mins.y, spec.hull_mins.z),
        Vec3::new(spec.hull_mins.x, spec.hull_maxs.y, spec.hull_mins.z),
        Vec3::new(spec.hull_maxs.x, spec.hull_maxs.y, spec.hull_mins.z),
        Vec3::new(spec.hull_mins.x, spec.hull_mins.y, spec.hull_maxs.z),
        Vec3::new(spec.hull_maxs.x, spec.hull_mins.y, spec.hull_maxs.z),
        Vec3::new(spec.hull_mins.x, spec.hull_maxs.y, spec.hull_maxs.z),
        Vec3::new(spec.hull_maxs.x, spec.hull_maxs.y, spec.hull_maxs.z),
    ];
    let mut mins = Vec3::splat(f32::INFINITY);
    let mut maxs = Vec3::splat(f32::NEG_INFINITY);
    for c in corners {
        let w = state.origin + forward * c.x + left * c.y + up * c.z;
        mins = mins.min(w);
        maxs = maxs.max(w);
    }
    (mins, maxs)
}

/// Compute the world Z-up seat anchor, eye position, and base angles for `seat_index`.
#[must_use]
pub fn vehicle_seat_world_transform(
    state: &VehicleMoveState,
    seat_index: u8,
) -> Option<SeatWorldPose> {
    let spec = state.spec();
    let seat = spec.seats.get(usize::from(seat_index))?;

    if seat.attached_to_turret {
        // Rotate seat offset relative to turret pivot by turret yaw while keeping hull pitch/roll.
        let pivot_world =
            vehicle_local_to_world(state.origin, state.hull_angles, spec.turret_pivot_local);
        let rel = seat.local_offset - spec.turret_pivot_local;
        let turret_angles = Vec3::new(state.hull_angles.x, state.turret_yaw, state.hull_angles.z);
        let origin = vehicle_local_to_world(pivot_world, turret_angles, rel);
        let eye_origin = vehicle_local_to_world(origin, turret_angles, seat.eye_offset);
        let aim_angles = match seat.role {
            SeatRole::Gunner => Vec3::new(state.top_mg_pitch, state.top_mg_yaw, 0.0),
            _ => Vec3::new(state.turret_pitch, state.turret_yaw, 0.0),
        };
        Some(SeatWorldPose {
            origin,
            eye_origin,
            angles_deg: aim_angles,
        })
    } else {
        let origin = vehicle_local_to_world(state.origin, state.hull_angles, seat.local_offset);
        let eye_origin = vehicle_local_to_world(
            state.origin,
            state.hull_angles,
            seat.local_offset + seat.eye_offset,
        );
        let base_angles = match seat.role {
            SeatRole::DriverGunner => Vec3::new(state.turret_pitch, state.turret_yaw, 0.0),
            _ => state.hull_angles,
        };
        Some(SeatWorldPose {
            origin,
            eye_origin,
            angles_deg: base_angles,
        })
    }
}

/// Compute the world Z-up muzzle origin and forward unit direction for the tank's main cannon.
#[must_use]
pub fn tank_cannon_muzzle(state: &VehicleMoveState) -> Option<(Vec3, Vec3)> {
    let spec = state.spec();
    if spec.main_cannon_damage <= 0 {
        return None;
    }
    let pivot = vehicle_local_to_world(state.origin, state.hull_angles, spec.turret_pivot_local);
    let aim_angles = Vec3::new(state.turret_pitch, state.turret_yaw, 0.0);
    let (fwd, right, up) = angle_vectors(aim_angles);
    let left = -right;
    let muzzle = pivot
        + fwd * spec.cannon_muzzle_offset.x
        + left * spec.cannon_muzzle_offset.y
        + up * spec.cannon_muzzle_offset.z;
    Some((muzzle, fwd.normalize_or_zero()))
}

/// Compute the world Z-up muzzle origin and forward unit direction for the tank's top-mounted MG.
#[must_use]
pub fn tank_top_mg_muzzle(state: &VehicleMoveState) -> Option<(Vec3, Vec3)> {
    let spec = state.spec();
    if spec.top_mg_damage <= 0 {
        return None;
    }
    let pivot_world =
        vehicle_local_to_world(state.origin, state.hull_angles, spec.turret_pivot_local);
    let turret_angles = Vec3::new(state.hull_angles.x, state.turret_yaw, state.hull_angles.z);
    let mg_pivot = vehicle_local_to_world(pivot_world, turret_angles, spec.top_mg_pivot_offset);
    let (fwd, _, _) = angle_vectors(Vec3::new(state.top_mg_pitch, state.top_mg_yaw, 0.0));
    let dir = fwd.normalize_or_zero();
    Some((mg_pivot + dir * 28.0, dir))
}

/// Find a safe, non-solid Z-up standing origin when a player exits `seat_index`.
///
/// Tests the seat's preferred exit offset first, followed by opposite side, rear, front, and roof
/// fallbacks using standing player hull clearance traces (`STAND_MINS..STAND_MAXS`) plus a short
/// ground-snap trace so exiting players never clip into terrain or walls.
#[must_use]
pub fn find_clear_exit_origin(
    state: &VehicleMoveState,
    seat_index: u8,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) -> Option<Vec3> {
    let spec = state.spec();
    let seat = spec.seats.get(usize::from(seat_index))?;
    let roof_z = spec.hull_maxs.z + (-STAND_MINS.z) + 12.0;
    let side_y = spec.hull_maxs.y + 42.0;
    let rear_x = spec.hull_mins.x - 42.0;
    let front_x = spec.hull_maxs.x + 42.0;

    let candidates = [
        seat.exit_local_offset,
        Vec3::new(
            seat.exit_local_offset.x,
            -seat.exit_local_offset.y,
            seat.exit_local_offset.z,
        ),
        Vec3::new(rear_x, 0.0, 28.0),
        Vec3::new(0.0, -side_y, 28.0),
        Vec3::new(0.0, side_y, 28.0),
        Vec3::new(front_x, 0.0, 28.0),
        Vec3::new(0.0, 0.0, roof_z),
    ];

    for local in candidates {
        let raised = vehicle_local_to_world(
            state.origin,
            Vec3::new(0.0, state.hull_angles.y, 0.0),
            local + Vec3::new(0.0, 0.0, 36.0),
        );
        // Check that the raised candidate itself is clear of solid geometry.
        let check = world.trace_world_and_entities(
            raised,
            raised,
            STAND_MINS,
            STAND_MAXS,
            pass_entity_num,
            MASK_PLAYERSOLID,
            true,
        );
        if check.start_solid || check.all_solid {
            continue;
        }
        // Drop smoothly toward the ground below the exit pad.
        let drop_end = raised - Vec3::new(0.0, 0.0, 128.0);
        let drop = world.trace_world_and_entities(
            raised,
            drop_end,
            STAND_MINS,
            STAND_MAXS,
            pass_entity_num,
            MASK_PLAYERSOLID,
            true,
        );
        let landed = if drop.all_solid || drop.start_solid {
            raised
        } else {
            drop.end_pos
        };
        // Final verification at the landed spot.
        let verify = world.trace_world_and_entities(
            landed,
            landed,
            STAND_MINS,
            STAND_MAXS,
            pass_entity_num,
            MASK_PLAYERSOLID,
            true,
        );
        if !verify.start_solid && !verify.all_solid {
            return Some(landed);
        }
    }

    None
}

/// Step deterministic vehicle physics (`bg_vmove`) from `state.command_time` to `input.server_time`
/// using fixed `cfg.pmove_msec` (8 ms) sub-steps against `world`.
///
/// Server authority and client prediction invoke the exact same function with the same
/// [`CollisionWorld`] so driver movement stays bit-identical.
pub fn vmove(
    state: &mut VehicleMoveState,
    input: &VehicleMoveInput,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
    cfg: &VmoveConfig,
) {
    let step_msec = cfg.pmove_msec.clamp(1, 33);
    if input.server_time <= state.command_time {
        return;
    }

    // Clamp catch-up window after stalls just like `bg_pmove`.
    if input.server_time - state.command_time > step_msec * MAX_VMOVE_STEPS_PER_CMD {
        state.command_time = input.server_time - step_msec * MAX_VMOVE_STEPS_PER_CMD;
    }

    let mut steps = 0;
    while state.command_time < input.server_time && steps < MAX_VMOVE_STEPS_PER_CMD {
        let next_time = (state.command_time + step_msec).min(input.server_time);
        let msec = next_time - state.command_time;
        state.command_time = next_time;
        if msec > 0 {
            vmove_single(state, input, msec, world, pass_entity_num, cfg);
        }
        steps += 1;
    }
}

fn vmove_single(
    state: &mut VehicleMoveState,
    input: &VehicleMoveInput,
    msec: i32,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
    cfg: &VmoveConfig,
) {
    let dt = (msec as f32) * 0.001;
    let spec = state.spec();

    // 1. Probe 4 hull corners to determine ground contact and terrain slope normal.
    let (grounded, avg_normal) = probe_ground_plane(state, world, pass_entity_num);
    state.grounded = grounded;
    state.ground_normal = avg_normal;

    // 2. Throttle & steering inputs (zeroed if unoccupied or destroyed).
    let throttle = if input.has_driver && !state.destroyed {
        (f32::from(input.forward_move) / 127.0).clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let steer = if input.has_driver && !state.destroyed {
        (f32::from(input.right_move) / 127.0).clamp(-1.0, 1.0)
    } else {
        0.0
    };
    // Both Space (+moveup > 0) and Crouch (+movedown < 0) engage the handbrake.
    let handbrake = state.destroyed || !input.has_driver || input.up_move != 0;

    // Horizontal forward and right basis from current hull yaw.
    let (fwd_h, right_h, _) = angle_vectors(Vec3::new(0.0, state.hull_angles.y, 0.0));
    let mut fwd_speed = state.velocity.dot(fwd_h);
    let mut lat_speed = state.velocity.dot(right_h);

    if grounded {
        // Yaw steering.
        if spec.tracked {
            // Tracked vehicles (Tank) can neutral-steer in place; positive right_move turns right (-yaw).
            state.hull_angles.y =
                normalize_deg_360(state.hull_angles.y - steer * spec.turn_rate_deg_per_sec * dt);
            state.steer_angle_deg = 0.0;
        } else {
            // Wheeled vehicles (Transport Truck): steering rate scales with motion and flips in reverse.
            let target_wheel = -steer * spec.max_steer_angle_deg;
            let wheel_step = 180.0 * dt;
            let diff = (target_wheel - state.steer_angle_deg).clamp(-wheel_step, wheel_step);
            state.steer_angle_deg += diff;

            let speed_factor = (fwd_speed.abs() / 120.0).clamp(0.0, 1.0);
            let dir_sign = if fwd_speed >= -1.0 { 1.0 } else { -1.0 };
            state.hull_angles.y = normalize_deg_360(
                state.hull_angles.y
                    - steer * dir_sign * speed_factor * spec.turn_rate_deg_per_sec * dt,
            );
        }

        // Recompute forward/right after yaw turn so traction redirects velocity cleanly.
        let (new_fwd, new_right, _) = angle_vectors(Vec3::new(0.0, state.hull_angles.y, 0.0));

        // Longitudinal acceleration / braking / rolling resistance.
        if handbrake {
            let decel = spec.brake_decel * dt;
            if fwd_speed.abs() <= decel {
                fwd_speed = 0.0;
            } else {
                fwd_speed -= fwd_speed.signum() * decel;
            }
        } else if throttle.abs() > 0.01 {
            let reversing_momentum =
                (throttle > 0.0 && fwd_speed < -4.0) || (throttle < 0.0 && fwd_speed > 4.0);
            let accel = if reversing_momentum {
                spec.brake_decel
            } else {
                spec.acceleration
            };
            fwd_speed += throttle * accel * dt;
            fwd_speed = fwd_speed.clamp(-spec.max_reverse_speed, spec.max_forward_speed);
        } else {
            let drag_factor = (1.0 - spec.rolling_drag * dt).max(0.0);
            fwd_speed *= drag_factor;
            if fwd_speed.abs() < 1.5 {
                fwd_speed = 0.0;
            }
        }

        // Lateral tire/track grip eliminates sideways skidding.
        let lat_factor = (1.0 - spec.lateral_grip * dt).max(0.0);
        lat_speed *= lat_factor;
        if lat_speed.abs() < 1.0 {
            lat_speed = 0.0;
        }

        // Project horizontal velocity onto terrain slope plane.
        let mut horiz_vel = new_fwd * fwd_speed + new_right * lat_speed;
        if avg_normal.z >= MIN_DRIVEABLE_NORMAL_Z {
            horiz_vel = project_velocity_onto_plane(horiz_vel, avg_normal);
        }
        state.velocity = horiz_vel;

        // Smoothly align hull pitch & roll to terrain slope normal.
        let target_pitch = new_fwd
            .dot(avg_normal)
            .clamp(-0.75, 0.75)
            .asin()
            .to_degrees();
        let target_roll = new_right
            .dot(avg_normal)
            .clamp(-0.65, 0.65)
            .asin()
            .to_degrees();
        let align_rate = (8.0 * dt).clamp(0.0, 1.0);
        state.hull_angles.x += (target_pitch - state.hull_angles.x) * align_rate;
        state.hull_angles.z += (target_roll - state.hull_angles.z) * align_rate;
    } else {
        // Airborne: apply gravity and gently level pitch/roll.
        state.velocity.z -= cfg.gravity * dt;
        let level_rate = (1.5 * dt).clamp(0.0, 1.0);
        state.hull_angles.x *= 1.0 - level_rate;
        state.hull_angles.z *= 1.0 - level_rate;
    }

    // 3. Move hull through CollisionWorld with step-up, slide-clipping, and downhill ground-snap.
    vehicle_step_slide_move(state, dt, world, pass_entity_num);

    // Keep grounded vehicles planted on terrain contours and gentle downhill slopes instead of
    // hovering above the surface.
    if state.grounded {
        let snap_dist = spec.step_height.clamp(4.0, 18.0);
        let snap_start = state.origin + Vec3::new(0.0, 0.0, 2.0);
        let snap_end = state.origin - Vec3::new(0.0, 0.0, snap_dist);
        let snap_tr = world.trace_world_and_entities(
            snap_start,
            snap_end,
            spec.hull_mins,
            spec.hull_maxs,
            pass_entity_num,
            MASK_PLAYERSOLID,
            false,
        );
        if snap_tr.fraction < 1.0
            && !snap_tr.all_solid
            && !snap_tr.start_solid
            && snap_tr.plane_normal.z >= MIN_DRIVEABLE_NORMAL_Z
        {
            state.origin = snap_tr.end_pos;
        }
    }

    // 4. Advance wheel / tread animation phase from signed forward motion.
    if spec.wheel_radius > 0.0 {
        let signed_dist = state.forward_speed() * dt;
        let delta_deg = (signed_dist / spec.wheel_radius).to_degrees();
        state.wheel_spin_deg = normalize_deg_360(state.wheel_spin_deg + delta_deg);
    }

    // 5. Slew Tank main turret and top-mounted MG.
    if !state.destroyed && spec.turret_slew_deg_per_sec > 0.0 {
        if input.has_driver {
            let max_slew = spec.turret_slew_deg_per_sec * dt;
            state.turret_yaw =
                approach_angle_deg(state.turret_yaw, input.driver_aim_angles.y, max_slew);
            let seat0 = &spec.seats[0];
            let target_pitch = input
                .driver_aim_angles
                .x
                .clamp(seat0.pitch_min_deg, seat0.pitch_max_deg);
            let pitch_delta = (target_pitch - state.turret_pitch).clamp(-max_slew, max_slew);
            state.turret_pitch =
                (state.turret_pitch + pitch_delta).clamp(seat0.pitch_min_deg, seat0.pitch_max_deg);
        }

        if let Some(mg_aim) = input.top_gunner_aim_angles {
            let max_mg_slew = 180.0 * dt;
            state.top_mg_yaw = approach_angle_deg(state.top_mg_yaw, mg_aim.y, max_mg_slew);
            if let Some(seat1) = spec.seats.get(1) {
                let target_pitch = mg_aim.x.clamp(seat1.pitch_min_deg, seat1.pitch_max_deg);
                let delta = (target_pitch - state.top_mg_pitch).clamp(-max_mg_slew, max_mg_slew);
                state.top_mg_pitch =
                    (state.top_mg_pitch + delta).clamp(seat1.pitch_min_deg, seat1.pitch_max_deg);
            }
        } else {
            // Unoccupied top MG slowly parks aligned with the main turret.
            state.top_mg_yaw = approach_angle_deg(state.top_mg_yaw, state.turret_yaw, 60.0 * dt);
            state.top_mg_pitch *= (1.0 - 4.0 * dt).max(0.0);
        }
    }
}

/// Probe four hull-footprint corners downward to detect ground contact and blended terrain normal.
///
/// Only reports `grounded = true` when the hull is actually resting near the surface (within
/// `4.0` units when airborne, or within `spec.step_height` when already grounded so downhill
/// traversal stays planted without floating in mid-air).
fn probe_ground_plane(
    state: &VehicleMoveState,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) -> (bool, Vec3) {
    let spec = state.spec();
    let yaw_only = Vec3::new(0.0, state.hull_angles.y, 0.0);
    let hx = (spec.hull_maxs.x * 0.72).max(16.0);
    let hy = (spec.hull_maxs.y * 0.72).max(16.0);
    let probe_top = 36.0;
    let max_clearance = if state.grounded {
        spec.step_height.max(12.0)
    } else {
        4.0
    };
    let probe_bottom = -(max_clearance + 4.0);

    let offsets = [
        Vec3::new(hx, hy, 0.0),
        Vec3::new(hx, -hy, 0.0),
        Vec3::new(-hx, hy, 0.0),
        Vec3::new(-hx, -hy, 0.0),
    ];

    let (forward, right, up) = angle_vectors(yaw_only);
    let left = -right;

    let mut normal_sum = Vec3::ZERO;
    let mut hits = 0u32;
    let mut min_clearance = f32::INFINITY;

    for off in offsets {
        let base = state.origin + forward * off.x + left * off.y;
        let start = base + up * probe_top;
        let end = base + up * probe_bottom;
        let tr = world.trace_world_and_entities(
            start,
            end,
            Vec3::ZERO,
            Vec3::ZERO,
            pass_entity_num,
            MASK_SOLID,
            false,
        );
        if tr.fraction < 1.0 && !tr.all_solid && tr.plane_normal.z >= MIN_DRIVEABLE_NORMAL_Z {
            let clearance = state.origin.z - tr.end_pos.z;
            min_clearance = min_clearance.min(clearance);
            normal_sum += tr.plane_normal;
            hits += 1;
        }
    }

    if hits > 0 && min_clearance <= max_clearance {
        (true, normal_sum.normalize_or_zero())
    } else {
        // Fallback center hull box probe so small bumps under the belly still register as grounded.
        let center_tr = world.trace_world_and_entities(
            state.origin + Vec3::new(0.0, 0.0, 4.0),
            state.origin - Vec3::new(0.0, 0.0, max_clearance.min(6.0)),
            spec.hull_mins,
            spec.hull_maxs,
            pass_entity_num,
            MASK_PLAYERSOLID,
            false,
        );
        if center_tr.fraction < 1.0
            && !center_tr.all_solid
            && center_tr.plane_normal.z >= MIN_DRIVEABLE_NORMAL_Z
        {
            (true, center_tr.plane_normal.normalize_or_zero())
        } else {
            (false, Vec3::Z)
        }
    }
}

/// Project horizontal velocity `vel` along the plane with upward normal `normal`, preserving speed.
fn project_velocity_onto_plane(vel: Vec3, normal: Vec3) -> Vec3 {
    let speed = vel.length();
    if speed <= 1e-4 || normal.z <= 0.1 {
        return vel;
    }
    let z = -(vel.x * normal.x + vel.y * normal.y) / normal.z;
    let projected = Vec3::new(vel.x, vel.y, z);
    let proj_len = projected.length();
    if proj_len > 1e-4 {
        projected * (speed / proj_len)
    } else {
        vel
    }
}

/// Move the vehicle hull by `velocity * dt` with terrain/ramp step-up and multi-plane slide clip.
fn vehicle_step_slide_move(
    state: &mut VehicleMoveState,
    dt: f32,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) {
    let spec = state.spec();
    let start_origin = state.origin;
    let start_velocity = state.velocity;

    let hit_wall = slide_move_hull(
        &mut state.origin,
        &mut state.velocity,
        dt,
        spec.hull_mins,
        spec.hull_maxs,
        world,
        pass_entity_num,
    );

    if !hit_wall || !state.grounded || spec.step_height <= 0.0 {
        return;
    }

    // Attempt step-up over gentle curbs, ramps, or heightfield ridges.
    let step_up_end = start_origin + Vec3::new(0.0, 0.0, spec.step_height);
    let up_tr = world.trace_world_and_entities(
        start_origin,
        step_up_end,
        spec.hull_mins,
        spec.hull_maxs,
        pass_entity_num,
        MASK_PLAYERSOLID,
        false,
    );
    if up_tr.all_solid || up_tr.start_solid {
        return;
    }

    let step_size = up_tr.end_pos.z - start_origin.z;
    if step_size <= 0.5 {
        return;
    }

    let mut stepped_origin = up_tr.end_pos;
    let mut stepped_vel = start_velocity;
    slide_move_hull(
        &mut stepped_origin,
        &mut stepped_vel,
        dt,
        spec.hull_mins,
        spec.hull_maxs,
        world,
        pass_entity_num,
    );

    // Push stepped hull back down onto the surface.
    let down_end = stepped_origin - Vec3::new(0.0, 0.0, step_size + 4.0);
    let down_tr = world.trace_world_and_entities(
        stepped_origin,
        down_end,
        spec.hull_mins,
        spec.hull_maxs,
        pass_entity_num,
        MASK_PLAYERSOLID,
        false,
    );
    if !down_tr.all_solid && !down_tr.start_solid {
        stepped_origin = down_tr.end_pos;
    }

    // Keep whichever path made more horizontal progress.
    let flat_dist = (state.origin - start_origin).truncate().length_squared();
    let step_dist = (stepped_origin - start_origin).truncate().length_squared();
    if step_dist > flat_dist + 1e-3 {
        state.origin = stepped_origin;
        state.velocity = stepped_vel;
        if down_tr.fraction < 1.0 && down_tr.plane_normal.z >= MIN_DRIVEABLE_NORMAL_Z {
            state.velocity =
                pm_clip_velocity(state.velocity, down_tr.plane_normal, VEHICLE_OVERCLIP);
        }
    }
}

fn slide_move_hull(
    origin: &mut Vec3,
    velocity: &mut Vec3,
    dt: f32,
    mins: Vec3,
    maxs: Vec3,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) -> bool {
    let mut time_left = dt;
    let mut bumped = false;

    for _ in 0..4 {
        if velocity.length_squared() < 1e-6 || time_left <= 1e-6 {
            break;
        }
        let end = *origin + *velocity * time_left;
        let tr = world.trace_world_and_entities(
            *origin,
            end,
            mins,
            maxs,
            pass_entity_num,
            MASK_PLAYERSOLID,
            false,
        );

        if tr.all_solid {
            velocity.z = 0.0;
            return true;
        }
        if tr.fraction > 0.0 {
            *origin = tr.end_pos;
        }
        if tr.fraction >= 1.0 {
            break;
        }

        bumped = true;
        time_left -= time_left * tr.fraction;
        *velocity = pm_clip_velocity(*velocity, tr.plane_normal, VEHICLE_OVERCLIP);
    }

    bumped
}

#[cfg(test)]
mod tests {
    use etgold_bsp::{
        EGW_FORMAT_VERSION, EgwHeightfieldTile, EgwHeightfieldTileData, EgwManifest, EgwSunLight,
    };

    use super::*;
    use crate::egw_collision::{EgwCollisionWorld, EgwHeightfieldData};

    fn flat_egw_world() -> EgwCollisionWorld {
        let res = 17u32;
        let tile = EgwHeightfieldTile {
            origin_xy: [-4096.0, -4096.0],
            tile_size: 8192.0,
            resolution: res,
            min_z: -64.0,
            max_z: 64.0,
            height_path: "maps/test/tile_0.ehf".to_owned(),
            splat_path: None,
            surface_flags: 0,
            material_layers: Vec::new(),
        };
        let mid = u16::MAX / 2;
        let data = EgwHeightfieldTileData {
            width: res,
            height: res,
            min_z: -64.0,
            max_z: 64.0,
            samples: vec![mid; (res * res) as usize],
        };
        let manifest = EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "flat_test".to_owned(),
            world_mins: [-4096.0, -4096.0, -64.0],
            world_maxs: [4096.0, 4096.0, 1024.0],
            navmesh_path: None,
            entity_string: String::new(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: EgwSunLight::default(),
            probe_volume: None,
            command_map: None,
            tiles: vec![tile.clone()],
            instances: Vec::new(),
            collision_brushes: Vec::new(),
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
        };
        EgwCollisionWorld::from_manifest(&manifest, vec![EgwHeightfieldData::new(tile, data)])
    }

    #[test]
    fn tank_pivots_in_place_drives_forward_and_slews_both_weapons() {
        let world = flat_egw_world();
        let cfg = VmoveConfig::default();
        let mut tank = VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(0.0, 0.0, 8.0), 0.0, 0);

        // Pivot right in place while aiming main turret to +90 deg and top MG to -45 deg.
        for step in 1..=25 {
            let input = VehicleMoveInput {
                server_time: step * 16,
                forward_move: 0,
                right_move: 127,
                up_move: 0,
                driver_aim_angles: Vec3::new(-12.0, 90.0, 0.0),
                has_driver: true,
                top_gunner_aim_angles: Some(Vec3::new(-30.0, 315.0, 0.0)),
            };
            vmove(&mut tank, &input, &world, 500, &cfg);
        }

        assert!(tank.grounded);
        // Tracked vehicle must turn even with zero forward throttle.
        assert!(shortest_deg_delta(0.0, tank.hull_angles.y) < -10.0);
        // Main turret slews toward +90 deg and elevates (-12 deg).
        assert!(tank.turret_yaw > 10.0 && tank.turret_yaw <= 90.5);
        assert!(tank.turret_pitch < -5.0);
        // Top MG tracks independent gunner aim.
        assert!(shortest_deg_delta(0.0, tank.top_mg_yaw) < -10.0);
        assert!(tank.top_mg_pitch < -10.0);

        // Drive forward and verify deterministic parity between two worlds.
        let mut client_tank = tank.clone();
        let start_pos = tank.origin;
        for step in 26..=75 {
            let input = VehicleMoveInput {
                server_time: step * 16,
                forward_move: 127,
                right_move: 0,
                up_move: 0,
                driver_aim_angles: Vec3::new(-5.0, 90.0, 0.0),
                has_driver: true,
                top_gunner_aim_angles: Some(Vec3::new(-10.0, 315.0, 0.0)),
            };
            vmove(&mut tank, &input, &world, 500, &cfg);
            vmove(&mut client_tank, &input, &world, 500, &cfg);
        }

        assert_eq!(
            tank, client_tank,
            "server/client bg_vmove must be bit-identical"
        );
        assert!(tank.origin.distance(start_pos) > 50.0);
    }

    #[test]
    fn truck_requires_speed_to_steer_and_has_driver_plus_six_rear_seats() {
        let world = flat_egw_world();
        let cfg = VmoveConfig::default();
        let spec = vehicle_spec(VehicleType::TransportTruck);
        assert_eq!(spec.seats.len(), 7);
        assert_eq!(spec.seats[0].role, SeatRole::Driver);
        for s in &spec.seats[1..] {
            assert_eq!(s.role, SeatRole::Passenger);
            assert!(s.exposed);
            assert!(s.can_fire_personal_weapon);
        }

        let mut truck = VehicleMoveState::spawn(
            VehicleType::TransportTruck,
            Vec3::new(0.0, 0.0, 8.0),
            0.0,
            0,
        );
        // Stationary steering must not pivot hull yaw.
        for step in 1..=20 {
            let input = VehicleMoveInput {
                server_time: step * 16,
                forward_move: 0,
                right_move: 127,
                up_move: 0,
                driver_aim_angles: Vec3::ZERO,
                has_driver: true,
                top_gunner_aim_angles: None,
            };
            vmove(&mut truck, &input, &world, 501, &cfg);
        }
        assert!(shortest_deg_delta(0.0, truck.hull_angles.y).abs() < 0.5);

        // Driving forward while steering turns smoothly.
        for step in 21..=80 {
            let input = VehicleMoveInput {
                server_time: step * 16,
                forward_move: 127,
                right_move: 127,
                up_move: 0,
                driver_aim_angles: Vec3::ZERO,
                has_driver: true,
                top_gunner_aim_angles: None,
            };
            vmove(&mut truck, &input, &world, 501, &cfg);
        }
        assert!(shortest_deg_delta(0.0, truck.hull_angles.y) < -15.0);
        assert!(truck.forward_speed() > 120.0);

        // Clear exit spot must be found for every seat.
        for seat_idx in 0..(spec.seats.len() as u8) {
            let exit = find_clear_exit_origin(&truck, seat_idx, &world, 501);
            assert!(exit.is_some(), "seat {seat_idx} should have a clear exit");
        }
    }

    #[test]
    fn vehicle_world_bounds_matches_transformed_corners_for_arbitrary_orientation() {
        for vehicle_type in [VehicleType::Tank, VehicleType::TransportTruck] {
            let mut state =
                VehicleMoveState::spawn(vehicle_type, Vec3::new(256.0, -512.0, 48.0), 137.5, 0);
            state.hull_angles = Vec3::new(-12.5, 137.5, 9.25);

            let (mins, maxs) = vehicle_world_bounds(&state);
            let spec = state.spec();
            let mut expected_mins = Vec3::splat(f32::INFINITY);
            let mut expected_maxs = Vec3::splat(f32::NEG_INFINITY);
            for x in [spec.hull_mins.x, spec.hull_maxs.x] {
                for y in [spec.hull_mins.y, spec.hull_maxs.y] {
                    for z in [spec.hull_mins.z, spec.hull_maxs.z] {
                        let w = vehicle_local_to_world(
                            state.origin,
                            state.hull_angles,
                            Vec3::new(x, y, z),
                        );
                        expected_mins = expected_mins.min(w);
                        expected_maxs = expected_maxs.max(w);
                    }
                }
            }
            assert_eq!(mins, expected_mins);
            assert_eq!(maxs, expected_maxs);
        }
    }
}
