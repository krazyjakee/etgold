//! Deterministic multi-crew drivable vehicle simulation (`bg_vmove`).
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
//! Hull collision: every hull is an oriented box ([`VehicleSpec::hull_mins`] /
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
    DynamicVehicleSpec, DynamicVehicleWeaponSpec, MAX_CUSTOM_VEHICLE_WEAPONS,
    MAX_HULL_COLLISION_BOXES, MAX_SUSPENSION_PROBES, MAX_VEHICLE_DEF_BYTES, MAX_VEHICLE_DEFS,
    MAX_VEHICLE_DISPLAY_NAME_LEN, MAX_VEHICLE_HEALTH, MAX_VEHICLE_NAME_LEN, MAX_VEHICLE_NODE_NAMES,
    MAX_VEHICLE_TAG_LEN, MAX_VEHICLE_VFS_PATH_LEN, MIN_SUSPENSION_PROBES,
    VEHICLE_DEF_SCHEMA_VERSION, VehicleAudioDef, VehicleAudioProfile, VehicleBuoyancyDef,
    VehicleClass, VehicleCustomWeaponDef, VehicleDamageMultipliers, VehicleDefError, VehicleDefId,
    VehicleDefRegistry, VehicleDefinition, VehicleEffectsDef, VehicleHandlingDef, VehicleHealthDef,
    VehicleHullBox, VehicleHullDef, VehicleMainCannonDef, VehicleRenderDef, VehicleSeatDef,
    VehicleSuspensionDef, VehicleTopMgDef, VehicleWeaponFireMode, VehicleWeaponsDef,
    canonical_vehicle_def_hash, format_vehicle_def_hash, normalize_vehicle_name, to_vehicle_spec,
    validate_vehicle_name, validate_vfs_path, vehicle_seat_weapon_muzzle_with_spec,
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

/// Distance (Quake units) behind the vehicle in third-person chase camera mode.
pub const VEHICLE_CHASE_CAM_BACK_DIST: f32 = 310.0;

/// Vertical elevation offset (Quake units) above the vehicle origin in third-person chase mode,
/// clearing the original Churchill turret roof and top-mounted MG nest.
pub const VEHICLE_CHASE_CAM_UP_OFFSET: f32 = 142.0;

/// Minimum orbit pitch (degrees, negative = looking upward) for the third-person chase arm so it
/// never dives into the ground behind the hull when aiming upward.
pub const VEHICLE_CHASE_CAM_PITCH_MIN_DEG: f32 = -14.0;

/// Maximum orbit pitch (degrees, positive = looking downward) for the third-person chase arm.
pub const VEHICLE_CHASE_CAM_PITCH_MAX_DEG: f32 = 24.0;

/// Half-extent (Quake units) of the collision trace box used to pull the chase camera in front of
/// solid world geometry.
pub const VEHICLE_CHASE_CAM_TRACE_HALF_EXTENT: f32 = 6.0;

/// Unit forward vector of the third-person chase arm for `view_angles_deg` (`[pitch, yaw, roll]`),
/// shared by client camera placement (`etgold-cgame`) and server visibility culling
/// (`etgold-server`).
#[must_use]
pub fn vehicle_chase_arm_direction(view_angles_deg: Vec3) -> Vec3 {
    let pitch = if view_angles_deg.x.is_finite() {
        view_angles_deg.x.clamp(
            VEHICLE_CHASE_CAM_PITCH_MIN_DEG,
            VEHICLE_CHASE_CAM_PITCH_MAX_DEG,
        )
    } else {
        0.0
    };
    let yaw = if view_angles_deg.y.is_finite() {
        view_angles_deg.y
    } else {
        0.0
    };
    let (fwd, _, _) = angle_vectors(Vec3::new(pitch, yaw, 0.0));
    fwd
}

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
        // W:ET `mountedMG42Player` (`CG_AttachBitsToTank`): the Churchill turret's `tag_player`
        // + `mg42nestbase` `tag_mg42nest` + `mg42nest` `tag_playerpo`, ~31 units above
        // `tag_player`, so the gunner stands waist-deep in the cupola behind the MG. Expressed
        // relative to `turret_pivot_local` as the stock turret draws it around `tag_turret`.
        local_offset: Vec3::new(-12.0, 14.25, 102.75),
        // Sight just above the MG (unchanged world eye point from the old crouched seat).
        eye_offset: Vec3::new(10.0, 1.75, 25.25),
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
    // Matches the Churchill turret barrel height (mid-turret z ≈ 86 above ground, between the
    // z = 72 hull deck and z = 104 turret roof) so shells clear low 48 u bridge parapets even at
    // full +12° gun depression.
    cannon_muzzle_offset: Vec3::new(112.0, 0.0, 20.0),
    main_cannon_reload_ms: 3500,
    main_cannon_damage: 220,
    main_cannon_splash_radius: 256.0,
    main_cannon_speed: 2400.0,
    // Matches the Churchill turret cupola's `tag_player` + `mg42nestbase` `tag_mg42nest` +
    // `mg42nest` `tag_mg42` gun pivot height (`(-6, 0, 66) + (-3.3, 16.1, 55.4) = (-9.3, 16.1,
    // 121.4)`, 6.6 u below the gunner's eye at `z = 128`, matching the Jagdpanther's cupola MG).
    top_mg_pivot_offset: Vec3::new(-3.3, 16.1, 55.4),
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
            class: if self.tracked {
                VehicleClass::Tracked
            } else {
                VehicleClass::Wheeled
            },
            buoyancy: None,
            turn_rate_deg_per_sec: self.turn_rate_deg_per_sec,
            max_steer_angle_deg: self.max_steer_angle_deg,
            wheel_radius: self.wheel_radius,
            step_height: self.step_height,
            turret_slew_deg_per_sec: self.turret_slew_deg_per_sec,
            turret_pivot_local: self.turret_pivot_local,
            has_top_mg: self.top_mg_damage > 0,
            top_mg_on_turret: self.turret_slew_deg_per_sec > 0.0
                && self
                    .seats
                    .iter()
                    .find(|s| s.role == SeatRole::Gunner)
                    .is_none_or(|s| s.attached_to_turret),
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
        spec.top_mg_attached_to_turret(),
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
mod tests;
