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
//!
//! Hull collision (#86, #87): every hull is an oriented box ([`VehicleSpec::hull_mins`] /
//! [`VehicleSpec::hull_maxs`] rotated by the hull angles, see [`trace_oriented_box`]) for players
//! and other vehicles, while [`vmove`] drives a raycast-suspension chassis (`chassis` module).

use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};

use crate::clipmap::angle_vectors;
use crate::collision_world::CollisionWorld;

mod chassis;
pub mod definition;
mod exit;
mod oriented_box;

pub use definition::{
    BUILTIN_TANK_VEHICLE_TOML, BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML, DynamicSeatSpec,
    DynamicVehicleSpec, MAX_HULL_COLLISION_BOXES, MAX_SUSPENSION_PROBES, MAX_VEHICLE_DEF_BYTES,
    MAX_VEHICLE_DEFS, MAX_VEHICLE_DISPLAY_NAME_LEN, MAX_VEHICLE_HEALTH, MAX_VEHICLE_NAME_LEN,
    MAX_VEHICLE_NODE_NAMES, MAX_VEHICLE_TAG_LEN, MAX_VEHICLE_VFS_PATH_LEN, MIN_SUSPENSION_PROBES,
    VEHICLE_DEF_SCHEMA_VERSION, VehicleAudioDef, VehicleAudioProfile, VehicleClass,
    VehicleDamageMultipliers, VehicleDefError, VehicleDefId, VehicleDefRegistry, VehicleDefinition,
    VehicleEffectsDef, VehicleHandlingDef, VehicleHealthDef, VehicleHullBox, VehicleHullDef,
    VehicleMainCannonDef, VehicleRenderDef, VehicleSeatDef, VehicleSuspensionDef, VehicleTopMgDef,
    VehicleWeaponsDef, canonical_vehicle_def_hash, format_vehicle_def_hash, normalize_vehicle_name,
    to_vehicle_spec, validate_vehicle_name, validate_vfs_path,
};
pub use exit::{
    find_clear_exit_origin, find_clear_exit_origin_with_spec, vehicle_roof_exit_origin,
    vehicle_roof_exit_origin_with_spec,
};
pub use oriented_box::{
    OrientedBox, is_oriented_hull_entity, mark_oriented_hull_entity, oriented_box_world_bounds,
    point_in_oriented_box, trace_oriented_box,
};

/// Maximum seats supported by any ETGold Native vehicle archetype (packed into 8-slot wire maps).
pub const MAX_VEHICLE_SEATS: usize = 8;

/// Default fixed simulation sub-step in milliseconds (`pmove_msec = 8`, 125 Hz).
pub const DEFAULT_VMOVE_MSEC: i32 = 8;

/// Maximum simulation sub-steps processed in a single [`vmove`] call to bound stall catch-up.
const MAX_VMOVE_STEPS_PER_CMD: i32 = 32;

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
    /// Local collision hull minimum in Z-up Quake units (`+X` forward, `+Y` left, `+Z` up),
    /// covering the rendered stock model; `z = 0` is the wheel / track contact plane at rest.
    /// Players and other vehicles collide with this box rotated by the hull angles.
    pub hull_mins: Vec3,
    /// Local collision hull maximum in Z-up Quake units (includes the turret on the Tank).
    pub hull_maxs: Vec3,
    /// Chassis ground clearance: [`vmove`]'s hull collision volume starts this far above the
    /// wheel contact plane, leaving smaller terrain bumps to the suspension probes.
    pub ground_clearance: f32,
    /// Local `z` of the main deck: top of [`vmove`]'s chassis volume outside the superstructure.
    pub deck_height: f32,
    /// Half length (local `x`, centred on [`Self::turret_pivot_local`]) of the superstructure /
    /// turret block whose chassis volume reaches [`Self::hull_maxs`]`.z` (`0.0` = none).
    pub superstructure_half_length: f32,
    /// Wheel / road-wheel suspension contact probes in local hull space (`x` forward, `y` left).
    pub suspension_probes: &'static [Vec2],
    /// Spring compression at rest under the vehicle's own weight (Quake units).
    pub suspension_sag: f32,
    /// Upward wheel travel above the rest contact plane before the bump stop (Quake units).
    pub suspension_travel: f32,
    /// Downward wheel droop below the rest contact plane that still counts as ground contact.
    pub suspension_droop: f32,
    /// Heave damping ratio (`0` = undamped bounce, `1` = critically damped).
    pub suspension_damping: f32,
    /// Rate (1/s) at which hull pitch / roll converge on the wheel-contact plane.
    pub tilt_rate: f32,
    /// Body pitch in degrees per `1 g` of longitudinal acceleration (brake dive, launch squat).
    pub body_pitch_per_g: f32,
    /// Body roll in degrees per `1 g` of cornering acceleration (leans out of turns).
    pub body_roll_per_g: f32,
    /// Steepest slope in degrees the drivetrain can climb and the brakes can hold.
    pub max_climb_deg: f32,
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
        exit_local_offset: Vec3::new(0.0, -104.0, 0.0),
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
        exit_local_offset: Vec3::new(0.0, 104.0, 0.0),
    },
];

/// Transport Truck seat table (1 Driver + 6 rear cargo-bed passengers along left/right benches).
const TRUCK_SEATS: [SeatSpec; 7] = [
    SeatSpec {
        index: 0,
        label: "Driver",
        role: SeatRole::Driver,
        tag_name: "tag_seat_driver",
        // Seated on the Opel Blitz cab bench behind the LHD steering wheel (`x = 65.5, y = 18`),
        // with comfortable headroom below the cab roof (`helmet top ≈ 93.5` under `98.5` window
        // top) and eyes centered in the windshield (`z ≈ 88.5`).
        local_offset: Vec3::new(48.5, 18.0, 69.0),
        eye_offset: Vec3::new(3.5, 0.0, 19.5),
        exposed: true,
        attached_to_turret: false,
        can_fire_personal_weapon: false,
        pitch_min_deg: -35.0,
        pitch_max_deg: 35.0,
        exit_local_offset: Vec3::new(56.0, 92.0, 0.0),
    },
    SeatSpec {
        index: 1,
        label: "Bed L1",
        role: SeatRole::Passenger,
        tag_name: "tag_seat_pass_1",
        local_offset: Vec3::new(-10.0, 22.0, 74.0),
        eye_offset: Vec3::new(0.0, 0.0, 18.0),
        exposed: true,
        attached_to_turret: false,
        can_fire_personal_weapon: true,
        pitch_min_deg: -75.0,
        pitch_max_deg: 65.0,
        exit_local_offset: Vec3::new(-176.0, 24.0, 0.0),
    },
    SeatSpec {
        index: 2,
        label: "Bed R1",
        role: SeatRole::Passenger,
        tag_name: "tag_seat_pass_2",
        local_offset: Vec3::new(-10.0, -22.0, 74.0),
        eye_offset: Vec3::new(0.0, 0.0, 18.0),
        exposed: true,
        attached_to_turret: false,
        can_fire_personal_weapon: true,
        pitch_min_deg: -75.0,
        pitch_max_deg: 65.0,
        exit_local_offset: Vec3::new(-176.0, -24.0, 0.0),
    },
    SeatSpec {
        index: 3,
        label: "Bed L2",
        role: SeatRole::Passenger,
        tag_name: "tag_seat_pass_3",
        local_offset: Vec3::new(-48.0, 22.0, 74.0),
        eye_offset: Vec3::new(0.0, 0.0, 18.0),
        exposed: true,
        attached_to_turret: false,
        can_fire_personal_weapon: true,
        pitch_min_deg: -75.0,
        pitch_max_deg: 65.0,
        exit_local_offset: Vec3::new(-176.0, 24.0, 0.0),
    },
    SeatSpec {
        index: 4,
        label: "Bed R2",
        role: SeatRole::Passenger,
        tag_name: "tag_seat_pass_4",
        local_offset: Vec3::new(-48.0, -22.0, 74.0),
        eye_offset: Vec3::new(0.0, 0.0, 18.0),
        exposed: true,
        attached_to_turret: false,
        can_fire_personal_weapon: true,
        pitch_min_deg: -75.0,
        pitch_max_deg: 65.0,
        exit_local_offset: Vec3::new(-176.0, -24.0, 0.0),
    },
    SeatSpec {
        index: 5,
        label: "Bed L3",
        role: SeatRole::Passenger,
        tag_name: "tag_seat_pass_5",
        local_offset: Vec3::new(-86.0, 22.0, 74.0),
        eye_offset: Vec3::new(0.0, 0.0, 18.0),
        exposed: true,
        attached_to_turret: false,
        can_fire_personal_weapon: true,
        pitch_min_deg: -75.0,
        pitch_max_deg: 65.0,
        exit_local_offset: Vec3::new(-176.0, 24.0, 0.0),
    },
    SeatSpec {
        index: 6,
        label: "Bed R3",
        role: SeatRole::Passenger,
        tag_name: "tag_seat_pass_6",
        local_offset: Vec3::new(-86.0, -22.0, 74.0),
        eye_offset: Vec3::new(0.0, 0.0, 18.0),
        exposed: true,
        attached_to_turret: false,
        can_fire_personal_weapon: true,
        pitch_min_deg: -75.0,
        pitch_max_deg: 65.0,
        exit_local_offset: Vec3::new(-176.0, -24.0, 0.0),
    },
];

/// Tank road-wheel probes: front, middle and rear of each track (`x` forward, `y` left).
const TANK_SUSPENSION_PROBES: [Vec2; 6] = [
    Vec2::new(112.0, 52.0),
    Vec2::new(112.0, -52.0),
    Vec2::new(0.0, 52.0),
    Vec2::new(0.0, -52.0),
    Vec2::new(-116.0, 52.0),
    Vec2::new(-116.0, -52.0),
];

/// Transport Truck wheel probes: front axle and rear dual-wheel axle (Opel Blitz `tag_w*`).
const TRUCK_SUSPENSION_PROBES: [Vec2; 4] = [
    Vec2::new(99.0, 42.0),
    Vec2::new(99.0, -42.0),
    Vec2::new(-71.0, 44.0),
    Vec2::new(-71.0, -44.0),
];

/// Static specification for [`VehicleType::Tank`].
///
/// The hull box matches the stock Churchill (`churchhill.md3` lifted `+20`, turret on top):
/// `x -148..144`, `y ±70`, tracks on `z = 0`, deck at `72`, turret roof at `104`.
pub const TANK_SPEC: VehicleSpec = VehicleSpec {
    vehicle_type: VehicleType::Tank,
    display_name: "Battle Tank",
    model_path: "models/vehicles/tank_lod0.glb",
    lod1_model_path: "models/vehicles/tank_lod1.glb",
    hull_mins: Vec3::new(-148.0, -70.0, 0.0),
    hull_maxs: Vec3::new(144.0, 70.0, 104.0),
    ground_clearance: 24.0,
    deck_height: 72.0,
    superstructure_half_length: 64.0,
    suspension_probes: &TANK_SUSPENSION_PROBES,
    suspension_sag: 7.0,
    suspension_travel: 16.0,
    suspension_droop: 12.0,
    suspension_damping: 0.5,
    tilt_rate: 8.0,
    body_pitch_per_g: 4.0,
    body_roll_per_g: 2.0,
    max_climb_deg: 36.0,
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
///
/// The hull box matches the stock Opel Blitz (`blitzbody.md3` centred `-140`): `x ±140`,
/// `y ±58`, wheels on `z = 0`, body underside at `~17`, roof at `106`.
pub const TRANSPORT_TRUCK_SPEC: VehicleSpec = VehicleSpec {
    vehicle_type: VehicleType::TransportTruck,
    display_name: "Transport Truck",
    model_path: "models/vehicles/transport_truck_lod0.glb",
    lod1_model_path: "models/vehicles/transport_truck_lod1.glb",
    hull_mins: Vec3::new(-140.0, -58.0, 0.0),
    hull_maxs: Vec3::new(140.0, 58.0, 106.0),
    ground_clearance: 18.0,
    deck_height: 106.0,
    superstructure_half_length: 0.0,
    suspension_probes: &TRUCK_SUSPENSION_PROBES,
    suspension_sag: 9.0,
    suspension_travel: 12.0,
    suspension_droop: 12.0,
    suspension_damping: 0.3,
    tilt_rate: 10.0,
    body_pitch_per_g: 6.0,
    body_roll_per_g: 5.0,
    max_climb_deg: 30.0,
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

impl VehicleSpec {
    /// Borrow a lightweight zero-allocation view for [`chassis`].
    #[must_use]
    fn as_chassis_ref(&self) -> chassis::ChassisSpecRef<'_> {
        let driver_pitch = self.seats.first().map(|s| chassis::SeatPitchRange {
            pitch_min_deg: s.pitch_min_deg,
            pitch_max_deg: s.pitch_max_deg,
            yaw_min_deg: None,
            yaw_max_deg: None,
        });
        let gunner_pitch = self.seats.get(1).map(|s| chassis::SeatPitchRange {
            pitch_min_deg: s.pitch_min_deg,
            pitch_max_deg: s.pitch_max_deg,
            yaw_min_deg: None,
            yaw_max_deg: None,
        });
        chassis::ChassisSpecRef {
            hull_mins: self.hull_mins,
            hull_maxs: self.hull_maxs,
            ground_clearance: self.ground_clearance,
            deck_height: self.deck_height,
            superstructure_half_length: self.superstructure_half_length,
            suspension_probes: self.suspension_probes,
            suspension_sag: self.suspension_sag,
            suspension_travel: self.suspension_travel,
            suspension_droop: self.suspension_droop,
            suspension_damping: self.suspension_damping,
            tilt_rate: self.tilt_rate,
            body_pitch_per_g: self.body_pitch_per_g,
            body_roll_per_g: self.body_roll_per_g,
            max_climb_deg: self.max_climb_deg,
            max_forward_speed: self.max_forward_speed,
            max_reverse_speed: self.max_reverse_speed,
            acceleration: self.acceleration,
            brake_decel: self.brake_decel,
            rolling_drag: self.rolling_drag,
            lateral_grip: self.lateral_grip,
            tracked: self.tracked,
            turn_rate_deg_per_sec: self.turn_rate_deg_per_sec,
            max_steer_angle_deg: self.max_steer_angle_deg,
            wheel_radius: self.wheel_radius,
            step_height: self.step_height,
            turret_slew_deg_per_sec: self.turret_slew_deg_per_sec,
            turret_pivot_local: self.turret_pivot_local,
            has_top_mg: self.top_mg_damage > 0,
            top_mg_slew_deg_per_sec: 180.0,
            driver_pitch,
            gunner_pitch,
        }
    }
}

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
    /// `true` when at least one suspension probe is in contact (output of [`vmove`]; never read
    /// back, so snapshots need not carry it).
    pub grounded: bool,
    /// Mean contact surface normal under the wheels (output of [`vmove`], `+Z` when airborne).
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
    vehicle_world_bounds_for_hull(state, spec.hull_mins, spec.hull_maxs)
}

/// Compute a conservative world-space AABB `(mins, maxs)` enclosing a rotated vehicle hull using
/// any data-driven [`DynamicVehicleSpec`].
#[must_use]
pub fn vehicle_world_bounds_with_spec(
    state: &VehicleMoveState,
    spec: &DynamicVehicleSpec,
) -> (Vec3, Vec3) {
    vehicle_world_bounds_for_hull(state, spec.hull_mins, spec.hull_maxs)
}

fn vehicle_world_bounds_for_hull(
    state: &VehicleMoveState,
    hull_mins: Vec3,
    hull_maxs: Vec3,
) -> (Vec3, Vec3) {
    let (forward, right, up) = angle_vectors(state.hull_angles);
    let left = -right;
    let corners = [
        Vec3::new(hull_mins.x, hull_mins.y, hull_mins.z),
        Vec3::new(hull_maxs.x, hull_mins.y, hull_mins.z),
        Vec3::new(hull_mins.x, hull_maxs.y, hull_mins.z),
        Vec3::new(hull_maxs.x, hull_maxs.y, hull_mins.z),
        Vec3::new(hull_mins.x, hull_mins.y, hull_maxs.z),
        Vec3::new(hull_maxs.x, hull_mins.y, hull_maxs.z),
        Vec3::new(hull_mins.x, hull_maxs.y, hull_maxs.z),
        Vec3::new(hull_maxs.x, hull_maxs.y, hull_maxs.z),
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
    Some(seat_world_transform_inner(
        state,
        spec.turret_pivot_local,
        seat.local_offset,
        seat.eye_offset,
        seat.attached_to_turret,
        seat.role,
    ))
}

/// Compute the world Z-up seat anchor, eye position, and base angles for `seat_index` using any
/// data-driven [`DynamicVehicleSpec`].
#[must_use]
pub fn vehicle_seat_world_transform_with_spec(
    state: &VehicleMoveState,
    spec: &DynamicVehicleSpec,
    seat_index: u8,
) -> Option<SeatWorldPose> {
    let seat = spec.seats.get(usize::from(seat_index))?;
    Some(seat_world_transform_inner(
        state,
        spec.turret_pivot_local,
        seat.local_offset,
        seat.eye_offset,
        seat.attached_to_turret,
        seat.role,
    ))
}

fn seat_world_transform_inner(
    state: &VehicleMoveState,
    turret_pivot_local: Vec3,
    local_offset: Vec3,
    eye_offset: Vec3,
    attached_to_turret: bool,
    role: SeatRole,
) -> SeatWorldPose {
    if attached_to_turret {
        // Rotate seat offset relative to turret pivot by turret yaw while keeping hull pitch/roll.
        let pivot_world =
            vehicle_local_to_world(state.origin, state.hull_angles, turret_pivot_local);
        let rel = local_offset - turret_pivot_local;
        let turret_angles = Vec3::new(state.hull_angles.x, state.turret_yaw, state.hull_angles.z);
        let origin = vehicle_local_to_world(pivot_world, turret_angles, rel);
        let eye_origin = vehicle_local_to_world(origin, turret_angles, eye_offset);
        let aim_angles = match role {
            SeatRole::Gunner => Vec3::new(state.top_mg_pitch, state.top_mg_yaw, 0.0),
            _ => Vec3::new(state.turret_pitch, state.turret_yaw, 0.0),
        };
        SeatWorldPose {
            origin,
            eye_origin,
            angles_deg: aim_angles,
        }
    } else {
        let origin = vehicle_local_to_world(state.origin, state.hull_angles, local_offset);
        let eye_origin =
            vehicle_local_to_world(state.origin, state.hull_angles, local_offset + eye_offset);
        let base_angles = match role {
            SeatRole::DriverGunner => Vec3::new(state.turret_pitch, state.turret_yaw, 0.0),
            SeatRole::Gunner => Vec3::new(state.top_mg_pitch, state.top_mg_yaw, 0.0),
            _ => state.hull_angles,
        };
        SeatWorldPose {
            origin,
            eye_origin,
            angles_deg: base_angles,
        }
    }
}

/// Compute the world Z-up muzzle origin and forward unit direction for the tank's main cannon.
#[must_use]
pub fn tank_cannon_muzzle(state: &VehicleMoveState) -> Option<(Vec3, Vec3)> {
    let spec = state.spec();
    cannon_muzzle_inner(
        state,
        spec.main_cannon_damage,
        spec.turret_pivot_local,
        spec.cannon_muzzle_offset,
    )
}

/// Compute the world Z-up muzzle origin and forward unit direction for any data-driven vehicle's
/// main cannon.
#[must_use]
pub fn vehicle_cannon_muzzle_with_spec(
    state: &VehicleMoveState,
    spec: &DynamicVehicleSpec,
) -> Option<(Vec3, Vec3)> {
    cannon_muzzle_inner(
        state,
        spec.main_cannon_damage,
        spec.turret_pivot_local,
        spec.cannon_muzzle_offset,
    )
}

fn cannon_muzzle_inner(
    state: &VehicleMoveState,
    main_cannon_damage: i32,
    turret_pivot_local: Vec3,
    cannon_muzzle_offset: Vec3,
) -> Option<(Vec3, Vec3)> {
    if main_cannon_damage <= 0 {
        return None;
    }
    let pivot = vehicle_local_to_world(state.origin, state.hull_angles, turret_pivot_local);
    let aim_angles = Vec3::new(state.turret_pitch, state.turret_yaw, 0.0);
    let (fwd, right, up) = angle_vectors(aim_angles);
    let left = -right;
    let muzzle = pivot
        + fwd * cannon_muzzle_offset.x
        + left * cannon_muzzle_offset.y
        + up * cannon_muzzle_offset.z;
    Some((muzzle, fwd.normalize_or_zero()))
}

/// Compute the world Z-up muzzle origin and forward unit direction for the tank's top-mounted MG.
#[must_use]
pub fn tank_top_mg_muzzle(state: &VehicleMoveState) -> Option<(Vec3, Vec3)> {
    let spec = state.spec();
    top_mg_muzzle_inner(
        state,
        spec.top_mg_damage,
        spec.turret_slew_deg_per_sec > 0.0,
        spec.turret_pivot_local,
        spec.top_mg_pivot_offset,
    )
}

/// Compute the world Z-up muzzle origin and forward unit direction for any data-driven vehicle's
/// mounted MG.
#[must_use]
pub fn vehicle_top_mg_muzzle_with_spec(
    state: &VehicleMoveState,
    spec: &DynamicVehicleSpec,
) -> Option<(Vec3, Vec3)> {
    top_mg_muzzle_inner(
        state,
        spec.top_mg_damage,
        spec.turret_slew_deg_per_sec > 0.0,
        spec.turret_pivot_local,
        spec.top_mg_pivot_offset,
    )
}

fn top_mg_muzzle_inner(
    state: &VehicleMoveState,
    top_mg_damage: i32,
    has_turret: bool,
    turret_pivot_local: Vec3,
    top_mg_pivot_offset: Vec3,
) -> Option<(Vec3, Vec3)> {
    if top_mg_damage <= 0 {
        return None;
    }
    let mg_pivot = if has_turret {
        let pivot_world =
            vehicle_local_to_world(state.origin, state.hull_angles, turret_pivot_local);
        let turret_angles = Vec3::new(state.hull_angles.x, state.turret_yaw, state.hull_angles.z);
        vehicle_local_to_world(pivot_world, turret_angles, top_mg_pivot_offset)
    } else {
        vehicle_local_to_world(state.origin, state.hull_angles, top_mg_pivot_offset)
    };
    let (fwd, _, _) = angle_vectors(Vec3::new(state.top_mg_pitch, state.top_mg_yaw, 0.0));
    let dir = fwd.normalize_or_zero();
    Some((mg_pivot + dir * 28.0, dir))
}

/// Step deterministic vehicle physics (`bg_vmove`) from `state.command_time` to `input.server_time`
/// using fixed `cfg.pmove_msec` (8 ms) sub-steps against `world`.
///
/// Each sub-step runs the raycast-suspension chassis (per-wheel spring probes, traction-limited
/// drivetrain, contact-plane pitch / roll, compound chassis sweep with step-up). The result only
/// depends on the networked kinematics (`origin`, `velocity`, `hull_angles`, `steer_angle_deg`,
/// `destroyed`, articulation) — `grounded` / `ground_normal` are outputs — so server authority and
/// client prediction replaying from a snapshot stay bit-identical.
pub fn vmove(
    state: &mut VehicleMoveState,
    input: &VehicleMoveInput,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
    cfg: &VmoveConfig,
) {
    let spec = state.spec().as_chassis_ref();
    vmove_inner(state, input, &spec, world, pass_entity_num, cfg);
}

/// Step deterministic vehicle physics (`bg_vmove`) using any data-driven [`DynamicVehicleSpec`].
///
/// Runs the exact same fixed-step raycast-suspension solver as [`vmove`], guaranteeing
/// bit-identical simulation between built-in [`VehicleSpec`] tables and parsed `.vehicle.toml`
/// definitions.
pub fn vmove_with_spec(
    state: &mut VehicleMoveState,
    input: &VehicleMoveInput,
    spec: &DynamicVehicleSpec,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
    cfg: &VmoveConfig,
) {
    let chassis_spec = spec.as_chassis_ref();
    vmove_inner(state, input, &chassis_spec, world, pass_entity_num, cfg);
}

fn vmove_inner(
    state: &mut VehicleMoveState,
    input: &VehicleMoveInput,
    spec: &chassis::ChassisSpecRef<'_>,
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
            chassis::vmove_single(state, input, spec, msec, world, pass_entity_num, cfg);
        }
        steps += 1;
    }
}

#[cfg(test)]
mod tests {
    use etgold_bsp::{
        EGW_FORMAT_VERSION, EgwHeightfieldTile, EgwHeightfieldTileData, EgwManifest, EgwSunLight,
    };

    use super::*;
    use crate::collision_world::LinkedEntity;
    use crate::contents::{CONTENTS_SOLID, ENTITYNUM_NONE, MASK_PLAYERSOLID};
    use crate::egw_collision::{EgwCollisionWorld, EgwHeightfieldData};
    use crate::wet_move::{STAND_MAXS, STAND_MINS};

    /// Single-tile EGW world over `[-4096, 4096]²` built from `tile` / `data`.
    fn egw_world(tile: EgwHeightfieldTile, data: EgwHeightfieldTileData) -> EgwCollisionWorld {
        let manifest = EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "vehicle_test".to_owned(),
            world_mins: [-4096.0, -4096.0, tile.min_z],
            world_maxs: [4096.0, 4096.0, tile.max_z + 1024.0],
            navmesh_path: None,
            grass_mask_path: None,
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
            grass_layers: Vec::new(),
        };
        EgwCollisionWorld::from_manifest(&manifest, vec![EgwHeightfieldData::new(tile, data)])
    }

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
            layer_surface_flags: Vec::new(),
        };
        let mid = u16::MAX / 2;
        let data = EgwHeightfieldTileData {
            width: res,
            height: res,
            min_z: -64.0,
            max_z: 64.0,
            samples: vec![mid; (res * res) as usize],
        };
        egw_world(tile, data)
    }

    /// 32-unit-grid heightfield world sampled from `height(x, y)`.
    fn heightfield_world(height: impl Fn(f32, f32) -> f32) -> EgwCollisionWorld {
        let res = 257u32;
        let (min_z, max_z) = (-512.0f32, 1024.0f32);
        let tile = EgwHeightfieldTile {
            origin_xy: [-4096.0, -4096.0],
            tile_size: 8192.0,
            resolution: res,
            min_z,
            max_z,
            height_path: "maps/test/hills.ehf".to_owned(),
            splat_path: None,
            surface_flags: 0,
            material_layers: Vec::new(),
            layer_surface_flags: Vec::new(),
        };
        let cell = 8192.0 / (res - 1) as f32;
        let mut samples = Vec::with_capacity((res * res) as usize);
        for gy in 0..res {
            for gx in 0..res {
                let x = -4096.0 + gx as f32 * cell;
                let y = -4096.0 + gy as f32 * cell;
                let z = height(x, y).clamp(min_z, max_z);
                let t = (z - min_z) / (max_z - min_z);
                samples.push((t * f32::from(u16::MAX)).round() as u16);
            }
        }
        let data = EgwHeightfieldTileData {
            width: res,
            height: res,
            min_z,
            max_z,
            samples,
        };
        egw_world(tile, data)
    }

    /// Gentle ~20 degree rolling hills along `x` with a slight cross slope.
    fn rolling_hills(x: f32, y: f32) -> f32 {
        90.0 * (x / 250.0).sin() + 24.0 * (y / 400.0).cos()
    }

    /// Step `state` for `ms` milliseconds of 16 ms driver commands.
    fn drive(
        state: &mut VehicleMoveState,
        world: &dyn CollisionWorld,
        ms: i32,
        forward_move: i8,
        right_move: i8,
        mut each: impl FnMut(&VehicleMoveState),
    ) {
        let cfg = VmoveConfig::default();
        let end = state.command_time + ms;
        let mut time = state.command_time;
        while time < end {
            time = (time + 16).min(end);
            let input = VehicleMoveInput {
                server_time: time,
                forward_move,
                right_move,
                up_move: 0,
                driver_aim_angles: Vec3::ZERO,
                has_driver: true,
                top_gunner_aim_angles: None,
            };
            vmove(state, &input, world, 500, &cfg);
            each(state);
        }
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

    #[test]
    fn vehicles_land_on_their_suspension_with_a_damped_bounce_then_rest() {
        let world = flat_egw_world();
        let cfg = VmoveConfig::default();
        for vehicle_type in [VehicleType::Tank, VehicleType::TransportTruck] {
            let mut v = VehicleMoveState::spawn(vehicle_type, Vec3::new(0.0, 0.0, 40.0), 30.0, 0);
            let mut lowest = f32::INFINITY;
            let mut rebounded = false;
            for step in 1..=400 {
                let input = VehicleMoveInput {
                    server_time: step * 16,
                    ..Default::default()
                };
                vmove(&mut v, &input, &world, 500, &cfg);
                if v.origin.z < lowest {
                    lowest = v.origin.z;
                } else if lowest < 20.0 && v.velocity.z > 5.0 {
                    rebounded = true;
                }
            }
            assert!(rebounded, "{vehicle_type:?} should bounce on its springs");
            assert!(v.grounded);
            assert_eq!(v.velocity, Vec3::ZERO, "{vehicle_type:?} came to rest");
            assert!(
                v.origin.z.abs() < 3.0,
                "{vehicle_type:?} rests on its wheels, got z = {}",
                v.origin.z
            );
            assert!(lowest < v.origin.z - 1.0, "springs compressed on landing");
            assert!(v.hull_angles.x.abs() < 0.5 && v.hull_angles.z.abs() < 0.5);
        }
    }

    #[test]
    fn tank_and_truck_drive_over_rolling_hills_without_getting_stuck() {
        let world = heightfield_world(rolling_hills);
        for vehicle_type in [VehicleType::Tank, VehicleType::TransportTruck] {
            let start = Vec3::new(-1_200.0, 0.0, rolling_hills(-1_200.0, 0.0) + 4.0);
            let mut v = VehicleMoveState::spawn(vehicle_type, start, 0.0, 0);
            let mut max_pitch = 0.0f32;
            let mut min_speed = f32::INFINITY;
            let mut steps = 0;
            drive(&mut v, &world, 8_000, 127, 0, |s| {
                steps += 1;
                max_pitch = max_pitch.max(s.hull_angles.x.abs());
                if steps > 150 {
                    min_speed = min_speed.min(s.forward_speed());
                }
                let ground = rolling_hills(s.origin.x, s.origin.y);
                assert!(
                    s.origin.z > ground - 24.0 && s.origin.z < ground + 120.0,
                    "{vehicle_type:?} left the terrain: {:?} over ground {ground}",
                    s.origin
                );
            });
            assert!(
                v.origin.x > 400.0,
                "{vehicle_type:?} should cross the hills, got {:?}",
                v.origin
            );
            assert!(
                min_speed > 60.0,
                "{vehicle_type:?} bogged down ({min_speed})"
            );
            assert!(
                max_pitch > 8.0,
                "{vehicle_type:?} hull should follow the hills"
            );
            assert!(max_pitch < 30.0);
            assert!(
                v.origin.y.abs() < 100.0,
                "{vehicle_type:?} drifted: {:?}",
                v.origin
            );
        }
    }

    #[test]
    fn driveable_ramps_climb_and_too_steep_faces_stop_without_wedging() {
        // 25 degree ramp: within the Tank's 36 degree climb limit.
        let ramp_25 =
            |x: f32, _y: f32| ((x - 300.0).max(0.0) * 25f32.to_radians().tan()).min(400.0);
        let world = heightfield_world(ramp_25);
        let mut tank = VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(0.0, 0.0, 4.0), 0.0, 0);
        drive(&mut tank, &world, 6_000, 127, 0, |_| {});
        assert!(
            tank.origin.z > 150.0,
            "a 25 degree ramp is climbable, got {:?}",
            tank.origin
        );

        // 50 degree face: steeper than any vehicle can climb.
        let ramp_50 =
            |x: f32, _y: f32| ((x - 300.0).max(0.0) * 50f32.to_radians().tan()).min(600.0);
        let world = heightfield_world(ramp_50);
        let mut tank = VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(0.0, 0.0, 4.0), 0.0, 0);
        let mut peak = f32::NEG_INFINITY;
        drive(&mut tank, &world, 4_000, 127, 0, |s| {
            peak = peak.max(s.origin.z)
        });
        assert!(
            peak < 80.0,
            "a 50 degree face is not climbable (peak z {peak})"
        );
        let pressed_x = tank.origin.x;
        drive(&mut tank, &world, 2_000, -127, 0, |_| {});
        assert!(
            tank.origin.x < pressed_x - 40.0,
            "reversing pulls the tank off the face ({pressed_x} -> {:?})",
            tank.origin
        );
        assert!(tank.grounded);
    }

    #[test]
    fn vmove_depends_only_on_networked_kinematics() {
        let world = heightfield_world(rolling_hills);
        let start = Vec3::new(-600.0, 40.0, rolling_hills(-600.0, 40.0) + 12.0);
        let mut server = VehicleMoveState::spawn(VehicleType::TransportTruck, start, 15.0, 0);
        drive(&mut server, &world, 1_200, 127, 40, |_| {});
        // A client rebuilds the state from snapshot fields only (no grounded / ground normal).
        let mut client = VehicleMoveState {
            grounded: false,
            ground_normal: Vec3::Z,
            ..server.clone()
        };
        drive(&mut server, &world, 1_500, 127, -60, |_| {});
        drive(&mut client, &world, 1_500, 127, -60, |_| {});
        assert_eq!(server, client, "bg_vmove replay must be bit-identical");
    }

    #[test]
    fn pivoting_against_a_wall_is_blocked_instead_of_rotating_into_it() {
        let mut world = flat_egw_world();
        world.link_entity(LinkedEntity::with_world_bounds(
            700,
            Vec3::ZERO,
            Vec3::ZERO,
            Vec3::new(-400.0, 71.0, -64.0),
            Vec3::new(400.0, 200.0, 300.0),
            CONTENTS_SOLID,
            None,
            ENTITYNUM_NONE,
        ));
        let mut tank = VehicleMoveState::spawn(VehicleType::Tank, Vec3::ZERO, 0.0, 0);
        drive(&mut tank, &world, 1_000, 0, 127, |_| {});
        assert!(
            shortest_deg_delta(0.0, tank.hull_angles.y).abs() < 2.0,
            "hull must not swing its rear into the wall, yaw {}",
            tank.hull_angles.y
        );
        // Driving along the wall still works.
        drive(&mut tank, &world, 1_000, 127, 0, |_| {});
        assert!(tank.origin.x > 50.0);
    }

    #[test]
    fn chassis_boxes_cover_the_hull_footprint_above_the_clearance() {
        for vehicle_type in [VehicleType::Tank, VehicleType::TransportTruck] {
            let spec = vehicle_spec(vehicle_type);
            let state = VehicleMoveState::spawn(vehicle_type, Vec3::new(10.0, 20.0, 30.0), 0.0, 0);
            let boxes = chassis::chassis_boxes(&state);
            assert!(boxes.len() >= 4);
            let mut lo = Vec3::splat(f32::INFINITY);
            let mut hi = Vec3::splat(f32::NEG_INFINITY);
            for (center, half) in &boxes {
                lo = lo.min(*center - *half);
                hi = hi.max(*center + *half);
                assert!(center.z - half.z >= state.origin.z + spec.ground_clearance - 0.01);
            }
            let expect_lo = state.origin + spec.hull_mins;
            let expect_hi = state.origin + spec.hull_maxs;
            assert!((lo.x - expect_lo.x).abs() < 0.01 && (lo.y - expect_lo.y).abs() < 0.01);
            assert!((hi.x - expect_hi.x).abs() < 0.01 && (hi.y - expect_hi.y).abs() < 0.01);
            assert!(
                (hi.z - expect_hi.z).abs() < 0.01,
                "{vehicle_type:?} top {}",
                hi.z
            );
        }
    }

    #[test]
    fn exit_spots_never_overlap_the_oriented_hull_at_any_heading() {
        for vehicle_type in [VehicleType::Tank, VehicleType::TransportTruck] {
            let spec = vehicle_spec(vehicle_type);
            for yaw in [0.0, 37.0, 90.0, 135.0, 222.5] {
                let mut world = flat_egw_world();
                let mut state =
                    VehicleMoveState::spawn(vehicle_type, Vec3::new(100.0, -50.0, 0.0), yaw, 0);
                state.hull_angles.x = 4.0;
                state.hull_angles.z = -3.0;
                let mut hull = LinkedEntity::with_world_bounds(
                    600,
                    state.origin,
                    state.hull_angles,
                    spec.hull_mins,
                    spec.hull_maxs,
                    CONTENTS_SOLID,
                    None,
                    ENTITYNUM_NONE,
                );
                mark_oriented_hull_entity(&mut hull);
                world.link_entity(hull);
                for seat in 0..spec.seats.len() as u8 {
                    let exit = find_clear_exit_origin(&state, seat, &world, 600)
                        .unwrap_or_else(|| panic!("{vehicle_type:?} yaw {yaw} seat {seat}"));
                    let own = trace_oriented_box(
                        exit,
                        exit,
                        STAND_MINS,
                        STAND_MAXS,
                        state.origin,
                        state.hull_angles,
                        spec.hull_mins,
                        spec.hull_maxs,
                        CONTENTS_SOLID,
                        false,
                    );
                    assert!(
                        !own.start_solid,
                        "{vehicle_type:?} yaw {yaw} seat {seat}: {exit:?}"
                    );
                    // The exiting player (not the vehicle) is the pass entity in pmove.
                    let tr = world.trace_world_and_entities(
                        exit,
                        exit,
                        STAND_MINS,
                        STAND_MAXS,
                        ENTITYNUM_NONE,
                        MASK_PLAYERSOLID,
                        true,
                    );
                    assert!(
                        !tr.start_solid,
                        "{vehicle_type:?} yaw {yaw} seat {seat}: {exit:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn boxed_in_crew_exit_onto_the_roof_never_inside_the_hull() {
        let mut world = flat_egw_world();
        let walls = [
            (
                Vec3::new(-400.0, -400.0, -64.0),
                Vec3::new(400.0, -72.0, 400.0),
            ),
            (
                Vec3::new(-400.0, 72.0, -64.0),
                Vec3::new(400.0, 400.0, 400.0),
            ),
            (
                Vec3::new(-400.0, -400.0, -64.0),
                Vec3::new(-150.0, 400.0, 400.0),
            ),
            (
                Vec3::new(146.0, -400.0, -64.0),
                Vec3::new(400.0, 400.0, 400.0),
            ),
        ];
        for (i, (mins, maxs)) in walls.into_iter().enumerate() {
            world.link_entity(LinkedEntity::with_world_bounds(
                700 + i as i32,
                Vec3::ZERO,
                Vec3::ZERO,
                mins,
                maxs,
                CONTENTS_SOLID,
                None,
                ENTITYNUM_NONE,
            ));
        }
        let tank = VehicleMoveState::spawn(VehicleType::Tank, Vec3::ZERO, 0.0, 0);
        let spec = tank.spec();
        let exit = find_clear_exit_origin(&tank, 0, &world, 600).expect("roof exit");
        assert!(
            exit.z + STAND_MINS.z >= spec.hull_maxs.z - 0.5,
            "boxed-in crew stand on the roof, got {exit:?}"
        );
        let roof = vehicle_roof_exit_origin(&tank, 0);
        let inside = trace_oriented_box(
            roof,
            roof,
            STAND_MINS,
            STAND_MAXS,
            tank.origin,
            tank.hull_angles,
            spec.hull_mins,
            spec.hull_maxs,
            CONTENTS_SOLID,
            false,
        );
        assert!(
            !inside.start_solid,
            "fallback roof spot {roof:?} is outside the hull"
        );
    }

    #[test]
    fn egw_world_traces_marked_vehicle_hulls_as_rotated_boxes() {
        let mut world = flat_egw_world();
        let tank = VehicleMoveState::spawn(VehicleType::Tank, Vec3::ZERO, 90.0, 0);
        let spec = tank.spec();
        let mut linked = LinkedEntity::with_world_bounds(
            600,
            tank.origin,
            tank.hull_angles,
            spec.hull_mins,
            spec.hull_maxs,
            CONTENTS_SOLID,
            None,
            ENTITYNUM_NONE,
        );
        mark_oriented_hull_entity(&mut linked);
        world.link_entity(linked);

        // Walking toward the yawed tank's nose stops at the nose, not at the axial box edge.
        let tr = world.trace_world_and_entities(
            Vec3::new(0.0, 400.0, 30.0),
            Vec3::new(0.0, 0.0, 30.0),
            STAND_MINS,
            STAND_MAXS,
            ENTITYNUM_NONE,
            MASK_PLAYERSOLID,
            true,
        );
        assert_eq!(tr.entity_num, 600);
        assert!(
            (tr.end_pos.y - (spec.hull_maxs.x + 18.0)).abs() < 1.0,
            "{:?}",
            tr.end_pos
        );
        // Walking past the rotated flank is clear (an axial box would block at x = 144 + 18).
        let flank = world.trace_world_and_entities(
            Vec3::new(100.0, 400.0, 30.0),
            Vec3::new(100.0, -400.0, 30.0),
            STAND_MINS,
            STAND_MAXS,
            ENTITYNUM_NONE,
            MASK_PLAYERSOLID,
            true,
        );
        assert_eq!(flank.fraction, 1.0);
        let probe_inside = world.point_contents_world_and_entities(Vec3::new(0.0, 130.0, 50.0), 0);
        assert_ne!(probe_inside & CONTENTS_SOLID, 0);
        let probe_flank = world.point_contents_world_and_entities(Vec3::new(130.0, 0.0, 50.0), 0);
        assert_eq!(probe_flank & CONTENTS_SOLID, 0);
    }

    #[test]
    fn vmove_with_builtin_toml_defs_is_bit_identical_to_static_vmove() {
        let world = heightfield_world(rolling_hills);
        let reg = VehicleDefRegistry::with_builtins();
        let cfg = VmoveConfig::default();

        for (vtype, def_id) in [
            (VehicleType::Tank, VehicleDefId::TANK),
            (VehicleType::TransportTruck, VehicleDefId::TRANSPORT_TRUCK),
        ] {
            let dyn_spec = reg.get_spec(def_id).expect("builtin dynamic spec");
            let start = Vec3::new(-900.0, 40.0, rolling_hills(-900.0, 40.0) + 12.0);
            let mut static_state = VehicleMoveState::spawn(vtype, start, 12.0, 0);
            let mut dynamic_state = static_state.clone();

            for step in 1..=150 {
                let input = VehicleMoveInput {
                    server_time: step * 16,
                    forward_move: 127,
                    right_move: if step % 40 < 20 { 64 } else { -48 },
                    up_move: 0,
                    driver_aim_angles: Vec3::new(-8.0, 90.0, 0.0),
                    has_driver: true,
                    top_gunner_aim_angles: Some(Vec3::new(-18.0, 210.0, 0.0)),
                };
                vmove(&mut static_state, &input, &world, 500, &cfg);
                vmove_with_spec(&mut dynamic_state, &input, dyn_spec, &world, 500, &cfg);
                assert_eq!(
                    static_state, dynamic_state,
                    "{vtype:?} diverged at step {step}"
                );
            }
            assert_eq!(
                vehicle_world_bounds(&static_state),
                vehicle_world_bounds_with_spec(&dynamic_state, dyn_spec)
            );
            assert_eq!(
                vehicle_seat_world_transform(&static_state, 0),
                vehicle_seat_world_transform_with_spec(&dynamic_state, dyn_spec, 0)
            );
            assert_eq!(
                tank_cannon_muzzle(&static_state),
                vehicle_cannon_muzzle_with_spec(&dynamic_state, dyn_spec)
            );
            assert_eq!(
                tank_top_mg_muzzle(&static_state),
                vehicle_top_mg_muzzle_with_spec(&dynamic_state, dyn_spec)
            );
        }
    }

    #[test]
    fn custom_jeep_toml_drives_steers_slews_rear_mg_and_exits_via_vmove_with_spec() {
        let jeep_toml = r#"
schema_version = 1
name = "jeep"
display_name = "Recon Jeep"
class = "wheeled"

[hull]
mins = [-68.0, -34.0, 0.0]
maxs = [68.0, 34.0, 56.0]
mass_kg = 1100.0
ground_clearance = 14.0
deck_height = 56.0

[handling]
max_forward_speed = 540.0
max_reverse_speed = 180.0
acceleration = 380.0
brake_decel = 520.0
rolling_drag = 1.1
lateral_grip = 9.5
turn_rate_deg_per_sec = 92.0
max_steer_angle_deg = 38.0
wheel_radius = 14.0
step_height = 20.0
max_climb_deg = 34.0

[suspension]
probes = [[48.0, 28.0], [48.0, -28.0], [-48.0, 28.0], [-48.0, -28.0]]
sag = 6.0
travel = 10.0
droop = 10.0
damping = 0.4
tilt_rate = 12.0

[health]
max_health = 180
default_respawn_ms = 20000

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [6.0, 14.0, 24.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
pitch_min_deg = -45.0
pitch_max_deg = 35.0
exit_local_offset = [10.0, 58.0, 0.0]

[[seats]]
label = "Rear MG"
role = "gunner"
attach_tag = "tag_seat_mg"
local_offset = [-36.0, 0.0, 36.0]
eye_offset = [0.0, 0.0, 28.0]
exposed = true
weapon_slot = "top_mg"
pitch_min_deg = -45.0
pitch_max_deg = 15.0
yaw_min_deg = -90.0
yaw_max_deg = 90.0
exit_local_offset = [-96.0, 0.0, 0.0]

[weapons.top_mg]
weapon_ref = "browning"
pivot_offset = [-24.0, 0.0, 52.0]
fire_interval_ms = 90
damage = 18
heat_per_shot = 10
cool_per_sec = 70.0
slew_deg_per_sec = 210.0

[render]
model_lod0 = "models/vehicles/jeep_lod0.glb"
"#;
        let mut reg = VehicleDefRegistry::with_builtins();
        let jeep_id = reg.register_from_toml(jeep_toml).expect("register jeep");
        let jeep_spec = reg.get_spec(jeep_id).expect("jeep spec");

        let world = flat_egw_world();
        let cfg = VmoveConfig::default();
        let mut jeep = VehicleMoveState::spawn(
            VehicleType::TransportTruck,
            Vec3::new(0.0, 0.0, 8.0),
            0.0,
            0,
        );

        // Drive forward faster than the truck's 420 u/s top speed and aim the yaw-clamped rear MG
        // to +160 deg (should clamp at +90 deg relative to hull yaw).
        for step in 1..=120 {
            let input = VehicleMoveInput {
                server_time: step * 16,
                forward_move: 127,
                right_move: 0,
                up_move: 0,
                driver_aim_angles: Vec3::ZERO,
                has_driver: true,
                top_gunner_aim_angles: Some(Vec3::new(-25.0, 160.0, 0.0)),
            };
            vmove_with_spec(&mut jeep, &input, jeep_spec, &world, 502, &cfg);
        }

        assert!(jeep.grounded);
        assert!(
            jeep.forward_speed() > 450.0,
            "jeep should exceed truck speed using its own 540 u/s spec, got {}",
            jeep.forward_speed()
        );
        let rel_mg_yaw = shortest_deg_delta(jeep.hull_angles.y, jeep.top_mg_yaw);
        assert!(
            (rel_mg_yaw - 90.0).abs() < 1.0,
            "rear MG yaw must respect [-90, +90] arc limit, got {rel_mg_yaw}"
        );
        assert!(jeep.top_mg_pitch < -20.0);
        assert!(vehicle_cannon_muzzle_with_spec(&jeep, jeep_spec).is_none());
        assert!(vehicle_top_mg_muzzle_with_spec(&jeep, jeep_spec).is_some());

        for seat_idx in 0..jeep_spec.seats.len() as u8 {
            let exit = find_clear_exit_origin_with_spec(&jeep, jeep_spec, seat_idx, &world, 502);
            assert!(
                exit.is_some(),
                "jeep seat {seat_idx} should find clear exit"
            );
        }
    }
}
