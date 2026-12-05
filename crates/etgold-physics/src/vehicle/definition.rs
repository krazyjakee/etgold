//! Data-driven vehicle definitions (`vehicles/<name>.vehicle.toml`) and runtime registry (#168).
//!
//! Pure-Rust (Bevy-free) schema in native id Tech 3 **right-handed Z-up `f32`** Quake units so
//! custom maps can ship new vehicle archetypes (jeeps, halftracks, armoured cars, etc.) while
//! running the exact same deterministic [`super::vmove_with_spec`] physics on server and client.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use glam::{Vec2, Vec3};
use serde::{Deserialize, Serialize};

use super::chassis::{ChassisSpecRef, SeatPitchRange};
use super::{
    MAX_VEHICLE_SEATS, SeatRole, VehicleMoveState, VehicleSpec, VehicleType, normalize_deg_360,
    shortest_deg_delta, vehicle_cannon_muzzle_with_spec, vehicle_local_to_world,
    vehicle_top_mg_muzzle_with_spec,
};
use crate::clipmap::angle_vectors;

/// Supported `.vehicle.toml` schema version.
pub const VEHICLE_DEF_SCHEMA_VERSION: u32 = 1;

/// Maximum byte size of an untrusted `.vehicle.toml` definition (64 KiB).
pub const MAX_VEHICLE_DEF_BYTES: usize = 64 * 1024;

/// Maximum registered vehicle definitions in a [`VehicleDefRegistry`] (`0..=254`, mapping to
/// wire `EntityState::modelindex` `1..=255` with `0` reserved as unset).
pub const MAX_VEHICLE_DEFS: usize = 255;

/// Maximum byte length of a normalized vehicle identifier (`[a-z0-9_-]`).
pub const MAX_VEHICLE_NAME_LEN: usize = 48;

/// Maximum byte length of a vehicle display name.
pub const MAX_VEHICLE_DISPLAY_NAME_LEN: usize = 64;

/// Minimum suspension contact probes required to fit a stable contact plane.
pub const MIN_SUSPENSION_PROBES: usize = 3;

/// Maximum suspension contact probes evaluated per vehicle (matches `chassis::MAX_PROBES`).
pub const MAX_SUSPENSION_PROBES: usize = 8;

/// Maximum optional hull sub-collision boxes declared on a definition.
pub const MAX_HULL_COLLISION_BOXES: usize = 16;

/// Maximum articulated node names in `track_nodes`, `wheel_nodes`, or `steerable_wheel_nodes`.
pub const MAX_VEHICLE_NODE_NAMES: usize = 16;

/// Maximum hull hit points supported by the 10-bit `EntityState::density` wire field (`0..=1023`).
pub const MAX_VEHICLE_HEALTH: i32 = 1023;

/// Maximum VFS path length accepted inside a vehicle definition.
pub const MAX_VEHICLE_VFS_PATH_LEN: usize = 128;

/// Maximum attachment tag or glTF node name length accepted inside a vehicle definition.
pub const MAX_VEHICLE_TAG_LEN: usize = 64;

/// Maximum custom weapon entries under `[[weapons.custom]]`.
pub const MAX_CUSTOM_VEHICLE_WEAPONS: usize = 8;

/// Maximum rounds per burst for data-driven vehicle weapons.
const MAX_WEAPON_BURST_COUNT: u8 = 12;
/// Maximum magazine/clip size for data-driven vehicle weapons (`0` = unlimited).
const MAX_WEAPON_CLIP_SIZE: u16 = 500;
/// Maximum random spread cone half-angle in degrees for data-driven vehicle weapons.
const MAX_WEAPON_SPREAD_DEG: f32 = 30.0;
/// Maximum projectile gravity multiplier for ballistic arcs.
const MAX_WEAPON_GRAVITY_SCALE: f32 = 4.0;
/// Default burst interval in milliseconds when `burst_count > 1`.
const DEFAULT_BURST_INTERVAL_MS: i32 = 80;
/// Default reload time in milliseconds for custom weapons with a clip.
const DEFAULT_CUSTOM_RELOAD_MS: i32 = 2_000;
/// Default hull draft below the water plane (Quake units).
const DEFAULT_BUOYANCY_DRAFT: f32 = 18.0;
/// Default max water speed (Quake units/sec).
const DEFAULT_WATER_MAX_SPEED: f32 = 300.0;
/// Default water propulsion acceleration (Quake units/sec²).
const DEFAULT_WATER_ACCEL: f32 = 180.0;
/// Default water rudder/thrust turn rate (degrees/sec).
const DEFAULT_WATER_TURN_RATE: f32 = 55.0;
/// Default hydrodynamic linear drag (1/sec).
const DEFAULT_WATER_DRAG: f32 = 1.8;
/// Default vertical buoyancy spring stiffness (1/sec²).
const DEFAULT_BUOYANCY_STIFFNESS: f32 = 16.0;

/// Minimum hull extent along any axis (Quake units).
const MIN_HULL_EXTENT: f32 = 16.0;
/// Maximum hull extent along any axis (Quake units).
const MAX_HULL_EXTENT: f32 = 1024.0;
/// Maximum local coordinate magnitude for offsets, probes, and hull bounds (Quake units).
const MAX_LOCAL_COORD: f32 = 1024.0;
/// Minimum vehicle mass in kilograms.
const MIN_MASS_KG: f32 = 50.0;
/// Maximum vehicle mass in kilograms.
const MAX_MASS_KG: f32 = 250_000.0;
/// Default top-MG traverse rate in degrees/sec when omitted from `[weapons.top_mg]`.
const DEFAULT_TOP_MG_SLEW_DEG_PER_SEC: f32 = 180.0;

/// Built-in canonical Battle Tank definition (bit-identical to [`super::TANK_SPEC`]).
pub const BUILTIN_TANK_VEHICLE_TOML: &str = include_str!("builtins/tank.vehicle.toml");

/// Built-in canonical Transport Truck definition (bit-identical to
/// [`super::TRANSPORT_TRUCK_SPEC`]).
pub const BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML: &str =
    include_str!("builtins/transport_truck.vehicle.toml");

/// Stock Allied tank (`allied_tank`: stock W:ET Churchill) team definition (#172).
pub const STOCK_ALLIED_TANK_VEHICLE_TOML: &str = include_str!("builtins/allied_tank.vehicle.toml");

/// Stock Axis tank (`axis_tank`: stock W:ET Jagdpanther) team definition (#172).
pub const STOCK_AXIS_TANK_VEHICLE_TOML: &str = include_str!("builtins/axis_tank.vehicle.toml");

/// Stock Allied transport truck (`allied_truck`) team definition (#172).
pub const STOCK_ALLIED_TRUCK_VEHICLE_TOML: &str =
    include_str!("builtins/allied_truck.vehicle.toml");

/// Stock Axis transport truck (`axis_truck`: stock W:ET Opel Blitz) team definition (#172).
pub const STOCK_AXIS_TRUCK_VEHICLE_TOML: &str = include_str!("builtins/axis_truck.vehicle.toml");

/// Stock per-team vehicle definitions `(name, toml)` (#172).
///
/// Unlike the pinned built-ins (`tank`, `transport_truck`) these are not part of
/// [`VehicleDefRegistry::with_builtins`]: servers register them after a map's own
/// `vehicles/*.vehicle.toml` (so a map shipping the same name overrides them), assign them normal
/// custom IDs and publish the ones a map uses; clients read them back through
/// [`stock_team_vehicle_def_toml`] when no `.pk3` carries the file. `vehicle_spawn` pads pick
/// them per owning team through `vehicle_role` ([`VehicleDefRegistry::resolve_role`]).
pub const STOCK_TEAM_VEHICLE_DEFS: [(&str, &str); 4] = [
    ("allied_tank", STOCK_ALLIED_TANK_VEHICLE_TOML),
    ("axis_tank", STOCK_AXIS_TANK_VEHICLE_TOML),
    ("allied_truck", STOCK_ALLIED_TRUCK_VEHICLE_TOML),
    ("axis_truck", STOCK_AXIS_TRUCK_VEHICLE_TOML),
];

/// Embedded stock team definition text for `vehicles/<name>.vehicle.toml`, or `None` when
/// `vfs_path` does not name one of [`STOCK_TEAM_VEHICLE_DEFS`].
#[must_use]
pub fn stock_team_vehicle_def_toml(vfs_path: &str) -> Option<&'static str> {
    let name = vfs_path
        .trim()
        .strip_prefix("vehicles/")?
        .strip_suffix(".vehicle.toml")?;
    STOCK_TEAM_VEHICLE_DEFS
        .iter()
        .find(|(stock, _)| stock.eq_ignore_ascii_case(name))
        .map(|(_, toml)| *toml)
}

/// Faction a team-specific [`VehicleDefinition`] belongs to (`team = "allies" | "axis"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VehicleFaction {
    /// Allied team (`TEAM_ALLIES`).
    Allies,
    /// Axis team (`TEAM_AXIS`).
    Axis,
}

/// Stable numeric identifier for a [`VehicleDefinition`] inside a [`VehicleDefRegistry`].
///
/// Built-in definitions always occupy IDs `0` (`tank`) and `1` (`transport_truck`); custom map
/// definitions receive sequential IDs starting at `2`.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct VehicleDefId(pub u16);

impl VehicleDefId {
    /// Built-in Battle Tank definition ID (`0`).
    pub const TANK: Self = Self(0);
    /// Built-in Transport Truck definition ID (`1`).
    pub const TRANSPORT_TRUCK: Self = Self(1);
    /// First ID assigned to custom map-provided vehicle definitions (`2`).
    pub const FIRST_CUSTOM_ID: u16 = 2;

    /// Map a legacy [`VehicleType`] to its canonical built-in [`VehicleDefId`].
    #[must_use]
    pub const fn from_vehicle_type(vtype: VehicleType) -> Self {
        match vtype {
            VehicleType::Tank => Self::TANK,
            VehicleType::TransportTruck => Self::TRANSPORT_TRUCK,
        }
    }

    /// Map a built-in [`VehicleDefId`] back to [`VehicleType`], or `None` for custom vehicles.
    #[must_use]
    pub const fn to_vehicle_type(self) -> Option<VehicleType> {
        match self.0 {
            0 => Some(VehicleType::Tank),
            1 => Some(VehicleType::TransportTruck),
            _ => None,
        }
    }

    /// Encode this ID into the `EntityState::modelindex` wire value (`1 = tank`,
    /// `2 = transport_truck`, `3+ = custom`; `0` is reserved as unset).
    #[must_use]
    pub const fn to_wire_modelindex(self) -> Option<i32> {
        if (self.0 as usize) < MAX_VEHICLE_DEFS {
            Some(self.0 as i32 + 1)
        } else {
            None
        }
    }

    /// Decode a wire `EntityState::modelindex` into a [`VehicleDefId`].
    #[must_use]
    pub const fn from_wire_modelindex(modelindex: i32) -> Option<Self> {
        if modelindex >= 1 && (modelindex as usize) <= MAX_VEHICLE_DEFS {
            Some(Self((modelindex - 1) as u16))
        } else {
            None
        }
    }
}

/// Drivetrain mobility class determining steering kinematics, water flotation, and fallback AI
/// behaviour.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VehicleClass {
    /// Tracked neutral-steer drivetrain (pivots in place).
    Tracked,
    /// Wheeled Ackermann drivetrain (steering scales with forward/reverse motion).
    #[default]
    Wheeled,
    /// Water-borne craft (buoyant and propelled on water, immobilized on dry land).
    Watercraft,
    /// Amphibious craft (drives on land and floats/propels on water).
    Amphibious,
}

impl VehicleClass {
    /// Returns `true` for tracked neutral-steer vehicles.
    #[must_use]
    pub const fn is_tracked(self) -> bool {
        matches!(self, Self::Tracked)
    }

    /// Returns `true` for watercraft and amphibious classes that float on `CONTENTS_WATER`.
    #[must_use]
    pub const fn can_float(self) -> bool {
        matches!(self, Self::Watercraft | Self::Amphibious)
    }

    /// Returns `true` for pure watercraft that cannot drive across dry land.
    #[must_use]
    pub const fn is_watercraft_only(self) -> bool {
        matches!(self, Self::Watercraft)
    }

    /// Returns `true` for amphibious vehicles capable of driving on both land and water.
    #[must_use]
    pub const fn is_amphibious(self) -> bool {
        matches!(self, Self::Amphibious)
    }
}

/// `[buoyancy]` optional water-plane flotation and marine propulsion tuning for
/// [`VehicleClass::Watercraft`] and [`VehicleClass::Amphibious`] vehicles.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleBuoyancyDef {
    /// Equilibrium immersion depth of the hull bottom below the water surface (Quake units).
    #[serde(default = "default_buoyancy_draft")]
    pub draft: f32,
    /// Maximum forward speed on water (Quake units/sec).
    #[serde(default = "default_water_max_speed")]
    pub water_max_speed: f32,
    /// Marine propulsion acceleration (Quake units/sec²).
    #[serde(default = "default_water_accel")]
    pub water_accel: f32,
    /// Marine rudder/thrust turn rate (degrees/sec).
    #[serde(default = "default_water_turn_rate")]
    pub water_turn_rate: f32,
    /// Hydrodynamic drag decay (1/sec).
    #[serde(default = "default_water_drag")]
    pub water_drag: f32,
    /// Vertical buoyancy restoring spring stiffness (1/sec²).
    #[serde(default = "default_buoyancy_stiffness")]
    pub buoyancy_stiffness: f32,
}

impl Default for VehicleBuoyancyDef {
    fn default() -> Self {
        Self {
            draft: DEFAULT_BUOYANCY_DRAFT,
            water_max_speed: DEFAULT_WATER_MAX_SPEED,
            water_accel: DEFAULT_WATER_ACCEL,
            water_turn_rate: DEFAULT_WATER_TURN_RATE,
            water_drag: DEFAULT_WATER_DRAG,
            buoyancy_stiffness: DEFAULT_BUOYANCY_STIFFNESS,
        }
    }
}

/// High-level engine audio synthesis profile referenced by `[audio] engine_profile`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VehicleAudioProfile {
    /// Heavy tracked diesel/petrol tank profile.
    Tank,
    /// Multi-gear wheeled transport truck profile.
    Truck,
    /// Generic vehicle engine profile.
    #[default]
    Generic,
}

/// Errors produced when parsing, validating, or registering a [`VehicleDefinition`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VehicleDefError {
    /// Raw TOML payload exceeded [`MAX_VEHICLE_DEF_BYTES`].
    TooLarge {
        /// Actual byte length.
        bytes: usize,
        /// Hard upper bound.
        max: usize,
    },
    /// TOML syntax or schema deserialization error.
    Parse(String),
    /// Bounds, path, seat, weapon, or consistency validation failure.
    Validation(String),
    /// A definition with the same normalized name is already registered.
    DuplicateName(String),
    /// A definition with the same [`VehicleDefId`] is already registered.
    DuplicateId(VehicleDefId),
    /// Registry reached [`MAX_VEHICLE_DEFS`].
    CapacityExceeded {
        /// Hard upper bound.
        max: usize,
    },
}

impl fmt::Display for VehicleDefError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge { bytes, max } => {
                write!(
                    f,
                    "vehicle definition is {bytes} bytes, over {max}-byte limit"
                )
            }
            Self::Parse(msg) => write!(f, "invalid vehicle TOML: {msg}"),
            Self::Validation(msg) => write!(f, "invalid vehicle definition: {msg}"),
            Self::DuplicateName(name) => {
                write!(f, "duplicate vehicle definition name '{name}'")
            }
            Self::DuplicateId(id) => write!(f, "duplicate vehicle definition id {}", id.0),
            Self::CapacityExceeded { max } => {
                write!(
                    f,
                    "vehicle definition registry capacity exceeded (max {max})"
                )
            }
        }
    }
}

impl std::error::Error for VehicleDefError {}

/// Optional local-space collision sub-box inside `[hull]` (`+X` forward, `+Y` left, `+Z` up).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleHullBox {
    /// Local box minimum corner in Z-up Quake units.
    pub mins: [f32; 3],
    /// Local box maximum corner in Z-up Quake units.
    pub maxs: [f32; 3],
}

/// `[hull]` physical bounds, clearance, and mass properties in native Z-up Quake units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleHullDef {
    /// Local oriented collision hull minimum `[x, y, z]`.
    pub mins: [f32; 3],
    /// Local oriented collision hull maximum `[x, y, z]`.
    pub maxs: [f32; 3],
    /// Vehicle mass in kilograms (used for momentum/impact scaling and metadata).
    #[serde(default = "default_mass_kg")]
    pub mass_kg: f32,
    /// Chassis ground clearance above the wheel/track contact plane (`z = 0`).
    pub ground_clearance: f32,
    /// Local `z` height of the main hull deck outside the superstructure (defaults to `maxs[2]`).
    #[serde(default)]
    pub deck_height: Option<f32>,
    /// Half-length along local `x` of the raised superstructure/turret (`0.0` = none).
    #[serde(default)]
    pub superstructure_half_length: f32,
    /// Optional local collision sub-boxes for authoring validation and compound hull docs.
    #[serde(default)]
    pub collision_boxes: Vec<VehicleHullBox>,
}

/// `[handling]` drivetrain speeds, steering, grip, and climb curve.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleHandlingDef {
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
    /// Lateral skid grip decay (1/sec).
    pub lateral_grip: f32,
    /// Maximum hull turn rate (degrees/sec).
    pub turn_rate_deg_per_sec: f32,
    /// Maximum visual front-wheel steering deflection (degrees; `0.0` for tracked).
    #[serde(default)]
    pub max_steer_angle_deg: f32,
    /// Wheel or drive-sprocket radius (Quake units) for visual spin animation.
    pub wheel_radius: f32,
    /// Maximum step/curb climb height during hull movement (Quake units).
    pub step_height: f32,
    /// Steepest slope in degrees the drivetrain can climb and hold.
    pub max_climb_deg: f32,
}

/// `[suspension]` raycast-suspension probes and chassis body-motion tuning.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleSuspensionDef {
    /// Local `[x, y]` wheel/road-wheel contact probes (`3..=8` entries, Z-up hull frame).
    pub probes: Vec<[f32; 2]>,
    /// Rest spring compression under vehicle weight (Quake units).
    pub sag: f32,
    /// Upward wheel travel above rest plane before bump stop (Quake units).
    pub travel: f32,
    /// Downward wheel droop below rest plane that still counts as ground contact (Quake units).
    pub droop: f32,
    /// Heave damping ratio (`0` = undamped, `1` = critically damped).
    pub damping: f32,
    /// Rate (1/s) at which hull pitch/roll converge onto the wheel-contact plane.
    pub tilt_rate: f32,
    /// Body pitch in degrees per `1 g` of longitudinal acceleration (dive/squat).
    #[serde(default = "default_body_pitch_per_g")]
    pub body_pitch_per_g: f32,
    /// Body roll in degrees per `1 g` of lateral cornering acceleration.
    #[serde(default = "default_body_roll_per_g")]
    pub body_roll_per_g: f32,
}

/// `[health.damage_multipliers]` per-damage-class scaling factors (`0.0` = immune).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleDamageMultipliers {
    /// Small-arms bullet multiplier (e.g. `0.0` for armoured tank, `0.25` for soft-skin truck).
    #[serde(default = "default_one")]
    pub bullet: f32,
    /// Generic explosive splash multiplier (grenades, mortar).
    #[serde(default = "default_one")]
    pub explosive: f32,
    /// Anti-tank rocket/cannon multiplier (Panzerfaust, tank shells).
    #[serde(default = "default_one")]
    pub anti_tank: f32,
    /// Satchel charge multiplier.
    #[serde(default = "default_one")]
    pub satchel: f32,
    /// Landmine multiplier.
    #[serde(default = "default_one")]
    pub landmine: f32,
    /// Airstrike multiplier.
    #[serde(default = "default_one")]
    pub airstrike: f32,
    /// Artillery multiplier.
    #[serde(default = "default_one")]
    pub artillery: f32,
    /// Flamethrower multiplier.
    #[serde(default = "default_one")]
    pub flamethrower: f32,
}

impl Default for VehicleDamageMultipliers {
    fn default() -> Self {
        Self {
            bullet: 1.0,
            explosive: 1.0,
            anti_tank: 1.0,
            satchel: 1.0,
            landmine: 1.0,
            airstrike: 1.0,
            artillery: 1.0,
            flamethrower: 1.0,
        }
    }
}

/// `[health]` hull durability, respawn timer, and damage multipliers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleHealthDef {
    /// Maximum hull hit points (`1..=1023`).
    pub max_health: i32,
    /// Default respawn delay in milliseconds after destruction.
    #[serde(default = "default_respawn_ms")]
    pub default_respawn_ms: i32,
    /// Per-damage-class scaling factors.
    #[serde(default)]
    pub damage_multipliers: VehicleDamageMultipliers,
}

/// Serde adapter accepting both `snake_case` (`"driver_gunner"`) and `PascalCase`
/// (`"DriverGunner"`) for [`SeatRole`] without altering [`SeatRole`]'s existing serde impl.
mod seat_role_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    use super::SeatRole;

    pub fn serialize<S>(role: &SeatRole, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let text = match role {
            SeatRole::Driver => "driver",
            SeatRole::DriverGunner => "driver_gunner",
            SeatRole::Gunner => "gunner",
            SeatRole::Passenger => "passenger",
        };
        serializer.serialize_str(text)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<SeatRole, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        match raw.trim().to_ascii_lowercase().as_str() {
            "driver" => Ok(SeatRole::Driver),
            "driver_gunner" | "drivergunner" => Ok(SeatRole::DriverGunner),
            "gunner" => Ok(SeatRole::Gunner),
            "passenger" => Ok(SeatRole::Passenger),
            other => Err(serde::de::Error::unknown_variant(
                other,
                &["driver", "driver_gunner", "gunner", "passenger"],
            )),
        }
    }
}

/// One `[[seats]]` entry defining crew role, attachment, camera offset, exposure, and aim arcs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleSeatDef {
    /// Human-readable seat label shown in the HUD.
    pub label: String,
    /// Functional crew role (`"driver"`, `"driver_gunner"`, `"gunner"`, `"passenger"`).
    #[serde(with = "seat_role_serde")]
    pub role: SeatRole,
    /// glTF / MD3 attachment tag name (`tag_seat_*`).
    pub attach_tag: String,
    /// Seat anchor offset in vehicle local Z-up coordinates.
    pub local_offset: [f32; 3],
    /// First-person eye offset relative to [`Self::local_offset`] (Z-up).
    pub eye_offset: [f32; 3],
    /// `true` if the occupant is externally visible and targetable (`false` = armoured/protected).
    #[serde(default = "default_true")]
    pub exposed: bool,
    /// `true` if the seat rotates with the main turret yaw.
    #[serde(default)]
    pub attached_to_turret: bool,
    /// `true` if the occupant can fire personal infantry weapons while seated.
    #[serde(default)]
    pub can_fire_personal_weapon: bool,
    /// Optional mounted weapon slot operated by this seat (`"main_cannon"` or `"top_mg"`).
    #[serde(default)]
    pub weapon_slot: Option<String>,
    /// Minimum pitch in id Tech 3 degrees (negative = aiming UP).
    pub pitch_min_deg: f32,
    /// Maximum pitch in id Tech 3 degrees (positive = aiming DOWN).
    pub pitch_max_deg: f32,
    /// Optional minimum relative yaw limit in degrees (`None` = unrestricted 360°).
    #[serde(default)]
    pub yaw_min_deg: Option<f32>,
    /// Optional maximum relative yaw limit in degrees (`None` = unrestricted 360°).
    #[serde(default)]
    pub yaw_max_deg: Option<f32>,
    /// Preferred disembark offset in vehicle local Z-up coordinates.
    pub exit_local_offset: [f32; 3],
}

/// Ballistic or instant-hit firing model for mounted vehicle weapons.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VehicleWeaponFireMode {
    /// Instant hitscan ray trace (default for mounted MGs).
    Hitscan,
    /// Simulated projectile with optional gravity arc and explosive splash (default for cannons).
    #[default]
    Projectile,
}

/// `[weapons.main_cannon]` primary turret/ordnance weapon specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleMainCannonDef {
    /// Optional reference to an existing weapon/ordnance profile (e.g. `"tank_cannon"`,
    /// `"panzerfaust"`).
    #[serde(default)]
    pub weapon_ref: Option<String>,
    /// Firing mode (`"projectile"` or `"hitscan"`; defaults to `"projectile"`).
    #[serde(default = "default_fire_mode_projectile")]
    pub fire_mode: VehicleWeaponFireMode,
    /// Main turret slew rate in degrees/sec.
    pub turret_slew_deg_per_sec: f32,
    /// Main turret pivot offset in local hull Z-up coordinates.
    pub turret_pivot_local: [f32; 3],
    /// Cannon muzzle offset relative to [`Self::turret_pivot_local`] along turret forward.
    pub muzzle_offset: [f32; 3],
    /// Optional glTF/MD3 muzzle tag name (defaults to `"tag_muzzle_cannon"`).
    #[serde(default)]
    pub muzzle_tag: Option<String>,
    /// Reload cooldown in milliseconds.
    pub reload_ms: i32,
    /// Optional explicit shot interval in milliseconds (defaults to `reload_ms`).
    #[serde(default)]
    pub fire_interval_ms: Option<i32>,
    /// Optional fire rate in rounds per minute (used if `fire_interval_ms` is omitted).
    #[serde(default)]
    pub rpm: Option<f32>,
    /// Direct hit and default peak splash damage.
    pub damage: i32,
    /// Explosive splash radius in Quake units.
    pub splash_radius: f32,
    /// Optional explicit peak splash damage (defaults to `damage` when `splash_radius > 0`).
    #[serde(default)]
    pub splash_damage: Option<i32>,
    /// Shell travel speed in Quake units/sec.
    pub projectile_speed: f32,
    /// Gravity multiplier (`0.0` = straight rocket, `1.0` = standard 800 u/s² arc).
    #[serde(default = "default_one")]
    pub gravity_scale: f32,
    /// Rounds fired per trigger pull (`1..=12`, default `1`).
    #[serde(default = "default_burst_count")]
    pub burst_count: u8,
    /// Delay between rounds within a burst in milliseconds (`15..=5000`).
    #[serde(default = "default_burst_interval_ms")]
    pub burst_interval_ms: i32,
    /// Magazine/salvo size before `reload_ms` triggers (`0` = single-shot cooldown).
    #[serde(default)]
    pub clip_size: u16,
    /// Random angular spread cone half-angle in degrees (`0.0..=30.0`).
    #[serde(default)]
    pub spread_deg: f32,
    /// Optional VFS `.wav` / `.ogg` fire sound override.
    #[serde(default)]
    pub fire_sound: Option<String>,
}

impl VehicleMainCannonDef {
    fn has_extended_params(&self) -> bool {
        self.fire_mode != VehicleWeaponFireMode::Projectile
            || self.fire_interval_ms.is_some()
            || self.rpm.is_some()
            || (self.gravity_scale - 1.0).abs() > 1e-4
            || self.splash_damage.is_some()
            || self.burst_count > 1
            || self.clip_size > 0
            || self.spread_deg > 0.0
            || self.fire_sound.is_some()
    }
}

/// `[weapons.top_mg]` secondary mounted machine gun specification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleTopMgDef {
    /// Optional reference to an existing W:ET weapon profile (e.g. `"mg42"`, `"browning"`).
    #[serde(default)]
    pub weapon_ref: Option<String>,
    /// Firing mode (`"hitscan"` or `"projectile"`; defaults to `"hitscan"`).
    #[serde(default = "default_fire_mode_hitscan")]
    pub fire_mode: VehicleWeaponFireMode,
    /// MG mount pivot offset relative to the main turret pivot (or hull origin if no turret).
    pub pivot_offset: [f32; 3],
    /// Optional glTF/MD3 muzzle tag name (defaults to `"tag_muzzle_top_mg"`).
    #[serde(default)]
    pub muzzle_tag: Option<String>,
    /// Fire interval between rounds in milliseconds.
    pub fire_interval_ms: i32,
    /// Optional fire rate in rounds per minute (overrides `fire_interval_ms` if provided).
    #[serde(default)]
    pub rpm: Option<f32>,
    /// Hitscan or direct-hit damage per round.
    pub damage: i32,
    /// Projectile muzzle speed in Quake units/sec (required when `fire_mode = "projectile"`).
    #[serde(default)]
    pub projectile_speed: f32,
    /// Gravity multiplier when `fire_mode = "projectile"` (`0.0` = linear, `1.0` = standard arc).
    #[serde(default = "default_one")]
    pub gravity_scale: f32,
    /// Optional explosive splash radius in Quake units (`0.0` = direct hit only).
    #[serde(default)]
    pub splash_radius: f32,
    /// Optional peak explosive splash damage (defaults to `damage` when `splash_radius > 0`).
    #[serde(default)]
    pub splash_damage: Option<i32>,
    /// Rounds fired per trigger pull (`1..=12`, default `1`).
    #[serde(default = "default_burst_count")]
    pub burst_count: u8,
    /// Delay between rounds within a burst in milliseconds (`15..=5000`).
    #[serde(default = "default_burst_interval_ms")]
    pub burst_interval_ms: i32,
    /// Optional magazine/clip size before `reload_ms` triggers (`0` = unlimited).
    #[serde(default)]
    pub clip_size: u16,
    /// Reload delay in milliseconds when `clip_size > 0` (`0` = disabled).
    #[serde(default)]
    pub reload_ms: i32,
    /// Random angular spread cone half-angle in degrees (`0.0..=30.0`).
    #[serde(default)]
    pub spread_deg: f32,
    /// Heat added per shot on the `0..=255` overheat scale.
    pub heat_per_shot: u8,
    /// Heat cooled per second.
    pub cool_per_sec: f32,
    /// Traverse slew rate in degrees/sec (defaults to `180.0`).
    #[serde(default = "default_top_mg_slew")]
    pub slew_deg_per_sec: f32,
    /// Optional VFS `.wav` / `.ogg` fire sound override.
    #[serde(default)]
    pub fire_sound: Option<String>,
}

impl VehicleTopMgDef {
    fn has_extended_params(&self) -> bool {
        self.fire_mode != VehicleWeaponFireMode::Hitscan
            || self.rpm.is_some()
            || self.projectile_speed > 0.0
            || self.splash_radius > 0.0
            || self.splash_damage.is_some()
            || self.burst_count > 1
            || self.clip_size > 0
            || self.reload_ms > 0
            || self.spread_deg > 0.0
            || self.fire_sound.is_some()
    }
}

/// One `[[weapons.custom]]` data-driven mounted weapon bound by any seat's `weapon_slot`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleCustomWeaponDef {
    /// Unique lowercase weapon slot identifier referenced by `[[seats]] weapon_slot`.
    pub slot: String,
    /// Optional reference to an existing W:ET weapon profile (metadata / icon fallback).
    #[serde(default)]
    pub weapon_ref: Option<String>,
    /// Firing mode (`"hitscan"` or `"projectile"`, default `"projectile"`).
    #[serde(default = "default_fire_mode_projectile")]
    pub fire_mode: VehicleWeaponFireMode,
    /// Weapon mount pivot offset in local hull (or turret) Z-up coordinates.
    #[serde(default)]
    pub pivot_offset: [f32; 3],
    /// Muzzle offset relative to [`Self::pivot_offset`] in the weapon's aim frame.
    #[serde(default)]
    pub muzzle_offset: [f32; 3],
    /// Optional glTF/MD3 muzzle tag name (e.g. `"tag_muzzle_rocket"`).
    #[serde(default)]
    pub muzzle_tag: Option<String>,
    /// Traverse slew rate in degrees/sec (`0.0` = coaxial / instant seat aim).
    #[serde(default = "default_top_mg_slew")]
    pub slew_deg_per_sec: f32,
    /// Direct hit damage per round or projectile (`1..=2000`).
    pub damage: i32,
    /// Fire interval between shots/bursts in milliseconds (derived from `rpm` if omitted).
    #[serde(default)]
    pub fire_interval_ms: Option<i32>,
    /// Alternative fire rate in rounds per minute (`fire_interval_ms` takes precedence if set).
    #[serde(default)]
    pub rpm: Option<f32>,
    /// Projectile muzzle velocity in Quake units/sec (required when `fire_mode = "projectile"`).
    #[serde(default)]
    pub projectile_speed: f32,
    /// Ballistic gravity multiplier (`0.0` = linear rocket, `1.0` = standard 800 u/s² arc).
    #[serde(default = "default_one")]
    pub gravity_scale: f32,
    /// Explosive splash radius in Quake units (`0.0` = direct hit only).
    #[serde(default)]
    pub splash_radius: f32,
    /// Peak explosive splash damage (defaults to `damage` when `splash_radius > 0`).
    #[serde(default)]
    pub splash_damage: Option<i32>,
    /// Rounds fired per trigger pull (`1..=12`, default `1`).
    #[serde(default = "default_burst_count")]
    pub burst_count: u8,
    /// Delay between rounds within a burst in milliseconds (`15..=5000`).
    #[serde(default = "default_burst_interval_ms")]
    pub burst_interval_ms: i32,
    /// Magazine/salvo size before `reload_ms` triggers (`0` = unlimited).
    #[serde(default)]
    pub clip_size: u16,
    /// Reload time in milliseconds when `clip_size > 0` (`50..=60000`).
    #[serde(default = "default_custom_reload_ms")]
    pub reload_ms: i32,
    /// Random angular spread cone half-angle in degrees (`0.0..=30.0`).
    #[serde(default)]
    pub spread_deg: f32,
    /// Optional heat added per shot (`0` = no overheat).
    #[serde(default)]
    pub heat_per_shot: u8,
    /// Heat cooled per second when `heat_per_shot > 0`.
    #[serde(default)]
    pub cool_per_sec: f32,
    /// Optional VFS `.wav` / `.ogg` fire sound override.
    #[serde(default)]
    pub fire_sound: Option<String>,
}

/// `[weapons]` optional mounted weapons table.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleWeaponsDef {
    /// Primary turret/cannon weapon (operated by a `driver_gunner` seat).
    #[serde(default)]
    pub main_cannon: Option<VehicleMainCannonDef>,
    /// Secondary mounted MG (operated by a `gunner` seat).
    #[serde(default)]
    pub top_mg: Option<VehicleTopMgDef>,
    /// Additional custom data-driven weapon slots bound by `[[seats]] weapon_slot`.
    #[serde(default)]
    pub custom: Vec<VehicleCustomWeaponDef>,
}

/// `[render]` model paths, damaged variants, and articulation node names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleRenderDef {
    /// Primary LOD0 model VFS path (`.glb` or `.md3`).
    pub model_lod0: String,
    /// Optional distant / Low-tier LOD1 model VFS path (`.glb` or `.md3`).
    #[serde(default)]
    pub model_lod1: Option<String>,
    /// Optional destroyed/damaged wreck model VFS path (`.glb` or `.md3`).
    #[serde(default)]
    pub damaged_model: Option<String>,
    /// Optional stock Allies hull `.md3` override (used by built-in stock vehicles).
    #[serde(default)]
    pub stock_hull_allies: Option<String>,
    /// Optional stock Axis hull `.md3` override.
    #[serde(default)]
    pub stock_hull_axis: Option<String>,
    /// Optional stock Allies turret `.md3` override.
    #[serde(default)]
    pub stock_turret_allies: Option<String>,
    /// Optional stock Axis turret `.md3` override.
    #[serde(default)]
    pub stock_turret_axis: Option<String>,
    /// Optional stock Axis damaged wreck `.md3` override.
    #[serde(default)]
    pub stock_damaged_axis: Option<String>,
    /// Optional articulated stock W:ET rig (`"churchill"` or `"opel_blitz"`) rendered instead of
    /// the model paths, as the built-in `tank` / `transport_truck` do ([`Self::stock_rig_type`]).
    #[serde(default)]
    pub stock_rig: Option<String>,
    /// Root hull glTF node name (defaults to `"hull"`).
    #[serde(default)]
    pub hull_node: Option<String>,
    /// Main turret glTF node name (e.g. `"turret"`).
    #[serde(default)]
    pub turret_node: Option<String>,
    /// Main cannon barrel glTF node name (e.g. `"barrel"`).
    #[serde(default)]
    pub barrel_node: Option<String>,
    /// Top-mounted MG glTF node name (e.g. `"top_mg_mount"`).
    #[serde(default)]
    pub top_mg_node: Option<String>,
    /// Track/tread glTF node names (e.g. `["tread_left", "tread_right"]`).
    #[serde(default)]
    pub track_nodes: Vec<String>,
    /// Spinning wheel glTF node names (e.g. `["wheel_fl", "wheel_fr", "wheel_rl", "wheel_rr"]`).
    #[serde(default)]
    pub wheel_nodes: Vec<String>,
    /// Subset of wheel glTF node names that deflect with steering
    /// (e.g. `["wheel_fl", "wheel_fr"]`).
    #[serde(default)]
    pub steerable_wheel_nodes: Vec<String>,
}

impl VehicleRenderDef {
    /// Built-in articulated stock rig selected by [`Self::stock_rig`]: `"churchill"` ->
    /// [`VehicleType::Tank`], `"opel_blitz"` -> [`VehicleType::TransportTruck`].
    #[must_use]
    pub fn stock_rig_type(&self) -> Option<VehicleType> {
        match self.stock_rig.as_deref()?.trim() {
            rig if rig.eq_ignore_ascii_case("churchill") => Some(VehicleType::Tank),
            rig if rig.eq_ignore_ascii_case("opel_blitz") => Some(VehicleType::TransportTruck),
            _ => None,
        }
    }
}

/// `[audio]` engine synthesis profile and sound-layer VFS paths.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleAudioDef {
    /// Engine synthesis tuning profile (`"tank"`, `"truck"`, or `"generic"`).
    #[serde(default)]
    pub engine_profile: Option<VehicleAudioProfile>,
    /// Idle engine loop VFS path (`.wav` / `.ogg`).
    #[serde(default)]
    pub idle_loop: Option<String>,
    /// Moving engine loop VFS path.
    #[serde(default)]
    pub move_loop: Option<String>,
    /// Engine rev-up transition cue VFS path (accepts `rev_up` or `revup`).
    #[serde(default, alias = "revup")]
    pub rev_up: Option<String>,
    /// Engine rev-down transition cue VFS path (accepts `rev_down` or `revdown`).
    #[serde(default, alias = "revdown")]
    pub rev_down: Option<String>,
    /// Optional continuous track clatter or tyre roll loop VFS path.
    #[serde(default)]
    pub track_or_tyre_loop: Option<String>,
    /// Optional turret traverse start cue.
    #[serde(default)]
    pub turret_start: Option<String>,
    /// Optional turret traverse continuous loop (accepts `turret_spin` or `turret_loop`).
    #[serde(default, alias = "turret_loop")]
    pub turret_spin: Option<String>,
    /// Optional turret traverse stop cue.
    #[serde(default)]
    pub turret_stop: Option<String>,
    /// Optional generic mounted weapon firing sound fallback.
    #[serde(default)]
    pub weapon_fire: Option<String>,
    /// Optional main weapon firing sound.
    #[serde(default)]
    pub main_weapon_fire: Option<String>,
    /// Optional mounted MG firing sound.
    #[serde(default)]
    pub mg_fire: Option<String>,
    /// Optional mounted MG overheat sound.
    #[serde(default)]
    pub mg_overheat: Option<String>,
    /// Optional vehicle destruction explosion sound.
    #[serde(default)]
    pub destruction: Option<String>,
    /// Optional suspension landing impact sound.
    #[serde(default)]
    pub suspension_thump: Option<String>,
    /// Optional horn one-shot, sounded by `+attack` from a seat with no weapon (e.g. the
    /// truck driver) and by bot drivers calling passengers aboard (#180).
    #[serde(default)]
    pub horn: Option<String>,
    /// Whether the engine model simulates multi-gear upshifts/downshifts.
    #[serde(default)]
    pub has_gears: Option<bool>,
}

impl VehicleAudioDef {
    /// Effective main-weapon firing sound override (`main_weapon_fire` then `weapon_fire`).
    #[must_use]
    pub fn effective_main_weapon_fire(&self) -> Option<&str> {
        self.main_weapon_fire
            .as_deref()
            .or(self.weapon_fire.as_deref())
    }

    /// Effective secondary/MG firing sound override (`mg_fire` then `weapon_fire`).
    #[must_use]
    pub fn effective_mg_fire(&self) -> Option<&str> {
        self.mg_fire.as_deref().or(self.weapon_fire.as_deref())
    }
}

/// `[effects]` optional `.etgfx` particle/visual effect hooks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleEffectsDef {
    /// Engine exhaust plume `.etgfx` path.
    #[serde(default)]
    pub exhaust: Option<String>,
    /// Low-health damage smoke `.etgfx` path.
    #[serde(default)]
    pub damaged_smoke: Option<String>,
    /// Critical-health fire `.etgfx` path.
    #[serde(default)]
    pub critical_fire: Option<String>,
    /// Vehicle destruction explosion/wreck `.etgfx` path.
    #[serde(default)]
    pub destruction: Option<String>,
    /// Main cannon muzzle blast `.etgfx` path.
    #[serde(default)]
    pub main_muzzle: Option<String>,
    /// Top MG muzzle flash `.etgfx` path.
    #[serde(default)]
    pub mg_muzzle: Option<String>,
}

/// Complete parsed and validated `vehicles/<name>.vehicle.toml` definition.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VehicleDefinition {
    /// Schema version (must equal [`VEHICLE_DEF_SCHEMA_VERSION`]).
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Unique lowercase vehicle identifier matching the filename stem
    /// (`vehicles/<name>.vehicle.toml`).
    pub name: String,
    /// Human-readable display name for HUD and kill feed.
    pub display_name: String,
    /// Drivetrain mobility class (`tracked` or `wheeled`).
    pub class: VehicleClass,
    /// Optional built-in archetype (`"tank"` / `"transport_truck"`) whose legacy behaviours
    /// (sprung-body tuning, damage and shell rules, fallback rig) this definition inherits; see
    /// [`DynamicVehicleSpec::legacy_vehicle_type`].
    #[serde(default)]
    pub archetype: Option<String>,
    /// Optional battlefield role (e.g. `"tank"`, `"transport_truck"`) that `vehicle_spawn` pads
    /// with a `vehicle_role` key resolve per owning team ([`VehicleDefRegistry::resolve_role`]).
    #[serde(default)]
    pub role: Option<String>,
    /// Faction this definition is the [`Self::role`] vehicle for (omitted = any team).
    #[serde(default)]
    pub team: Option<VehicleFaction>,
    /// Hull collision bounds, clearance, and mass.
    pub hull: VehicleHullDef,
    /// Speed, acceleration, braking, steering, and climb limits.
    pub handling: VehicleHandlingDef,
    /// Optional water-plane buoyancy & marine propulsion tuning (`watercraft` / `amphibious`).
    #[serde(default)]
    pub buoyancy: Option<VehicleBuoyancyDef>,
    /// Raycast suspension probes and chassis tilt dynamics.
    pub suspension: VehicleSuspensionDef,
    /// Hull durability, respawn delay, and damage multipliers.
    pub health: VehicleHealthDef,
    /// Ordered crew seats (`1..=MAX_VEHICLE_SEATS`; seat 0 must be a driver).
    pub seats: Vec<VehicleSeatDef>,
    /// Optional mounted weapons.
    #[serde(default)]
    pub weapons: VehicleWeaponsDef,
    /// Model paths and articulation node metadata.
    pub render: VehicleRenderDef,
    /// Engine audio profile and sound layer paths.
    #[serde(default)]
    pub audio: VehicleAudioDef,
    /// `.etgfx` effect hooks for exhaust, damage, and destruction.
    #[serde(default)]
    pub effects: VehicleEffectsDef,
}

/// Owned runtime seat specification produced by [`to_vehicle_spec`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DynamicSeatSpec {
    /// Zero-based seat index (`0..MAX_VEHICLE_SEATS`).
    pub index: u8,
    /// Human-readable HUD label.
    pub label: String,
    /// Crew role governing input routing and weapon control.
    pub role: SeatRole,
    /// glTF / MD3 attachment tag name.
    pub tag_name: String,
    /// Anchor offset in local hull Z-up coordinates.
    pub local_offset: Vec3,
    /// First-person eye offset relative to [`Self::local_offset`].
    pub eye_offset: Vec3,
    /// `true` if externally visible and targetable.
    pub exposed: bool,
    /// `true` if rotating with the main turret yaw.
    pub attached_to_turret: bool,
    /// `true` if personal infantry weapons can be fired from this seat.
    pub can_fire_personal_weapon: bool,
    /// Optional mounted weapon slot name (`"main_cannon"`, `"top_mg"`).
    pub weapon_slot: Option<String>,
    /// Minimum pitch in id Tech 3 degrees (negative = UP).
    pub pitch_min_deg: f32,
    /// Maximum pitch in id Tech 3 degrees (positive = DOWN).
    pub pitch_max_deg: f32,
    /// Optional minimum relative yaw arc limit in degrees.
    pub yaw_min_deg: Option<f32>,
    /// Optional maximum relative yaw arc limit in degrees.
    pub yaw_max_deg: Option<f32>,
    /// Preferred disembark offset in local hull Z-up coordinates.
    pub exit_local_offset: Vec3,
}

/// Resolved runtime specification for a mounted vehicle weapon slot (`main_cannon`, `top_mg`, or
/// `[[weapons.custom]]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DynamicVehicleWeaponSpec {
    /// Weapon slot identifier (e.g. `"main_cannon"`, `"top_mg"`, `"rocket_pod"`).
    pub slot: String,
    /// Optional reference W:ET weapon profile name.
    pub weapon_ref: Option<String>,
    /// Ballistic projectile vs instant hitscan firing mode.
    pub fire_mode: VehicleWeaponFireMode,
    /// Local pivot offset relative to hull (or turret when seat is `attached_to_turret`).
    pub pivot_offset: Vec3,
    /// Muzzle offset relative to [`Self::pivot_offset`] along aim axes.
    pub muzzle_offset: Vec3,
    /// Optional glTF/MD3 muzzle tag name.
    pub muzzle_tag: Option<String>,
    /// Traverse slew rate (degrees/sec).
    pub slew_deg_per_sec: f32,
    /// Direct hit damage per round or projectile.
    pub damage: i32,
    /// Effective shot/burst cooldown interval in milliseconds.
    pub fire_interval_ms: i32,
    /// Projectile muzzle speed in Quake units/sec (`0.0` for hitscan).
    pub projectile_speed: f32,
    /// Gravity multiplier for ballistic arc (`0.0` = linear, `1.0` = standard 800 u/s²).
    pub gravity_scale: f32,
    /// Explosive splash radius in Quake units (`0.0` = direct hit only).
    pub splash_radius: f32,
    /// Peak explosive splash damage (`0` when `splash_radius <= 0.0`).
    pub splash_damage: i32,
    /// Rounds fired per burst (`1..=12`).
    pub burst_count: u8,
    /// Delay between rounds within a burst in milliseconds.
    pub burst_interval_ms: i32,
    /// Magazine/salvo size before `reload_ms` triggers (`0` = unlimited).
    pub clip_size: u16,
    /// Reload duration in milliseconds when clip empties (or cannon cooldown).
    pub reload_ms: i32,
    /// Random angular spread cone half-angle in degrees (`0.0` = pinpoint).
    pub spread_deg: f32,
    /// Heat added per shot (`0` = no overheat).
    pub heat_per_shot: u8,
    /// Heat cooled per second.
    pub cool_per_sec: f32,
    /// Optional VFS `.wav` / `.ogg` fire sound override.
    pub fire_sound: Option<String>,
}

/// Owned runtime physics and gameplay specification converted from any [`VehicleDefinition`].
///
/// Mirrors every field of [`VehicleSpec`] without requiring `'static` borrows, allowing custom
/// map-loaded vehicles to execute the exact same deterministic [`super::vmove_with_spec`] code
/// path as [`super::TANK_SPEC`] and [`super::TRANSPORT_TRUCK_SPEC`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DynamicVehicleSpec {
    /// Canonical lowercase vehicle name (e.g. `"tank"`, `"willys_jeep"`).
    pub name: String,
    /// Display name for HUD and kill feed.
    pub display_name: String,
    /// Drivetrain mobility class (`Tracked` or `Wheeled`).
    pub class: VehicleClass,
    /// Legacy built-in archetype if this definition represents a built-in vehicle or declares
    /// `archetype` (e.g. the stock team tanks/trucks inherit `tank` / `transport_truck` rules).
    pub legacy_vehicle_type: Option<VehicleType>,
    /// Primary LOD0 model VFS path.
    pub model_path: String,
    /// Distant / Low-tier LOD1 model VFS path (falls back to `model_path` when omitted).
    pub lod1_model_path: String,
    /// Local oriented collision hull minimum in Z-up Quake units.
    pub hull_mins: Vec3,
    /// Local oriented collision hull maximum in Z-up Quake units.
    pub hull_maxs: Vec3,
    /// Vehicle mass in kilograms.
    pub mass_kg: f32,
    /// Chassis ground clearance above the wheel contact plane.
    pub ground_clearance: f32,
    /// Local `z` of the main deck outside the superstructure.
    pub deck_height: f32,
    /// Half-length of the superstructure/turret block (`0.0` = none).
    pub superstructure_half_length: f32,
    /// Wheel / road-wheel suspension contact probes in local hull space (`x` forward, `y` left).
    pub suspension_probes: Vec<Vec2>,
    /// Rest spring compression (Quake units).
    pub suspension_sag: f32,
    /// Upward wheel travel above rest plane (Quake units).
    pub suspension_travel: f32,
    /// Downward wheel droop below rest plane (Quake units).
    pub suspension_droop: f32,
    /// Heave damping ratio.
    pub suspension_damping: f32,
    /// Hull pitch/roll convergence rate (1/s).
    pub tilt_rate: f32,
    /// Body pitch in degrees per `1 g` of longitudinal acceleration.
    pub body_pitch_per_g: f32,
    /// Body roll in degrees per `1 g` of cornering acceleration.
    pub body_roll_per_g: f32,
    /// Steepest climbable slope in degrees.
    pub max_climb_deg: f32,
    /// Maximum hull hit points (`1..=1023`).
    pub max_health: i32,
    /// Per-damage-class scaling multipliers.
    pub damage_multipliers: VehicleDamageMultipliers,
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
    /// Lateral grip decay (1/sec).
    pub lateral_grip: f32,
    /// `true` for tracked neutral-steer vehicles; `false` for wheeled Ackermann steering.
    pub tracked: bool,
    /// Maximum hull turn rate (degrees/sec).
    pub turn_rate_deg_per_sec: f32,
    /// Maximum visual front-wheel steering deflection (degrees).
    pub max_steer_angle_deg: f32,
    /// Wheel / drive-sprocket radius (Quake units).
    pub wheel_radius: f32,
    /// Maximum step/curb climb height (Quake units).
    pub step_height: f32,
    /// Main turret slew rate (degrees/sec; `0.0` if no main turret).
    pub turret_slew_deg_per_sec: f32,
    /// Main turret pivot offset in local hull Z-up coordinates.
    pub turret_pivot_local: Vec3,
    /// Main cannon muzzle offset relative to [`Self::turret_pivot_local`].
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
    /// Heat added per top-MG shot (`0..=255`).
    pub top_mg_heat_per_shot: u8,
    /// Heat cooled per second on the top MG.
    pub top_mg_cool_per_sec: f32,
    /// Top-mounted MG traverse slew rate (degrees/sec).
    pub top_mg_slew_deg_per_sec: f32,
    /// Default respawn delay in milliseconds after destruction.
    pub default_respawn_ms: i32,
    /// Optional water-plane buoyancy & marine propulsion tuning (`Watercraft` / `Amphibious`).
    pub buoyancy: Option<VehicleBuoyancyDef>,
    /// Custom or extended data-driven weapon specifications (`[[weapons.custom]]` and extended
    /// `main_cannon` / `top_mg` overrides).
    pub custom_weapons: Vec<DynamicVehicleWeaponSpec>,
    /// Seat specifications (`1..=MAX_VEHICLE_SEATS`).
    pub seats: Vec<DynamicSeatSpec>,
}

impl DynamicVehicleSpec {
    /// Convert a static built-in [`VehicleSpec`] into a [`DynamicVehicleSpec`].
    #[must_use]
    pub fn from_static(spec: &VehicleSpec) -> Self {
        let name = spec.vehicle_type.as_str().to_owned();
        let class = if spec.tracked {
            VehicleClass::Tracked
        } else {
            VehicleClass::Wheeled
        };
        let seats = spec
            .seats
            .iter()
            .map(|s| DynamicSeatSpec {
                index: s.index,
                label: s.label.to_owned(),
                role: s.role,
                tag_name: s.tag_name.to_owned(),
                local_offset: s.local_offset,
                eye_offset: s.eye_offset,
                exposed: s.exposed,
                attached_to_turret: s.attached_to_turret,
                can_fire_personal_weapon: s.can_fire_personal_weapon,
                weapon_slot: match s.role {
                    SeatRole::DriverGunner => Some("main_cannon".to_owned()),
                    SeatRole::Gunner => Some("top_mg".to_owned()),
                    SeatRole::Driver | SeatRole::Passenger => None,
                },
                pitch_min_deg: s.pitch_min_deg,
                pitch_max_deg: s.pitch_max_deg,
                yaw_min_deg: None,
                yaw_max_deg: None,
                exit_local_offset: s.exit_local_offset,
            })
            .collect();
        Self {
            name,
            display_name: spec.display_name.to_owned(),
            class,
            legacy_vehicle_type: Some(spec.vehicle_type),
            model_path: spec.model_path.to_owned(),
            lod1_model_path: spec.lod1_model_path.to_owned(),
            hull_mins: spec.hull_mins,
            hull_maxs: spec.hull_maxs,
            mass_kg: default_mass_kg(),
            ground_clearance: spec.ground_clearance,
            deck_height: spec.deck_height,
            superstructure_half_length: spec.superstructure_half_length,
            suspension_probes: spec.suspension_probes.to_vec(),
            suspension_sag: spec.suspension_sag,
            suspension_travel: spec.suspension_travel,
            suspension_droop: spec.suspension_droop,
            suspension_damping: spec.suspension_damping,
            tilt_rate: spec.tilt_rate,
            body_pitch_per_g: spec.body_pitch_per_g,
            body_roll_per_g: spec.body_roll_per_g,
            max_climb_deg: spec.max_climb_deg,
            max_health: spec.max_health,
            damage_multipliers: VehicleDamageMultipliers::default(),
            max_forward_speed: spec.max_forward_speed,
            max_reverse_speed: spec.max_reverse_speed,
            acceleration: spec.acceleration,
            brake_decel: spec.brake_decel,
            rolling_drag: spec.rolling_drag,
            lateral_grip: spec.lateral_grip,
            tracked: spec.tracked,
            turn_rate_deg_per_sec: spec.turn_rate_deg_per_sec,
            max_steer_angle_deg: spec.max_steer_angle_deg,
            wheel_radius: spec.wheel_radius,
            step_height: spec.step_height,
            turret_slew_deg_per_sec: spec.turret_slew_deg_per_sec,
            turret_pivot_local: spec.turret_pivot_local,
            cannon_muzzle_offset: spec.cannon_muzzle_offset,
            main_cannon_reload_ms: spec.main_cannon_reload_ms,
            main_cannon_damage: spec.main_cannon_damage,
            main_cannon_splash_radius: spec.main_cannon_splash_radius,
            main_cannon_speed: spec.main_cannon_speed,
            top_mg_pivot_offset: spec.top_mg_pivot_offset,
            top_mg_fire_interval_ms: spec.top_mg_fire_interval_ms,
            top_mg_damage: spec.top_mg_damage,
            top_mg_heat_per_shot: spec.top_mg_heat_per_shot,
            top_mg_cool_per_sec: spec.top_mg_cool_per_sec,
            top_mg_slew_deg_per_sec: DEFAULT_TOP_MG_SLEW_DEG_PER_SEC,
            default_respawn_ms: spec.default_respawn_ms,
            buoyancy: None,
            custom_weapons: Vec::new(),
            seats,
        }
    }

    /// Whether drivers seated in this vehicle may use the third-person chase camera.
    ///
    /// Tracked armoured vehicles (tanks) default to third-person chase with a first-person gunner
    /// optic toggle (`weapalt`). Wheeled vehicles (light cars, transport trucks) are restricted to
    /// first-person cab view.
    #[must_use]
    pub const fn allows_driver_chase_camera(&self) -> bool {
        self.tracked
    }

    /// `true` when the top MG mount rides on the main turret rather than directly on the hull.
    #[must_use]
    pub fn top_mg_attached_to_turret(&self) -> bool {
        self.turret_slew_deg_per_sec > 0.0
            && self
                .seats
                .iter()
                .find(|s| s.role == SeatRole::Gunner)
                .is_none_or(|s| s.attached_to_turret)
    }

    /// World reference yaw (degrees) that `seats[seat_index]`'s optional
    /// `[yaw_min_deg, yaw_max_deg]` traverse arc is measured relative to.
    #[must_use]
    pub fn seat_yaw_reference_deg(&self, state: &super::VehicleMoveState, seat_index: u8) -> f32 {
        let is_gunner = self
            .seats
            .get(usize::from(seat_index))
            .is_some_and(|s| s.role == SeatRole::Gunner);
        if is_gunner && self.top_mg_attached_to_turret() {
            state.turret_yaw
        } else {
            state.hull_angles.y
        }
    }

    /// Resolve the runtime [`DynamicVehicleWeaponSpec`] for a named weapon `slot`
    /// (`"main_cannon"`, `"top_mg"`, or any `[[weapons.custom]]` slot).
    #[must_use]
    pub fn weapon_for_slot(&self, slot: &str) -> Option<DynamicVehicleWeaponSpec> {
        if let Some(custom) = self.custom_weapons.iter().find(|w| w.slot == slot) {
            return Some(custom.clone());
        }
        match slot {
            "main_cannon" if self.main_cannon_damage > 0 => Some(DynamicVehicleWeaponSpec {
                slot: "main_cannon".to_owned(),
                weapon_ref: None,
                fire_mode: VehicleWeaponFireMode::Projectile,
                pivot_offset: self.turret_pivot_local,
                muzzle_offset: self.cannon_muzzle_offset,
                muzzle_tag: None,
                slew_deg_per_sec: self.turret_slew_deg_per_sec,
                damage: self.main_cannon_damage,
                fire_interval_ms: self.main_cannon_reload_ms.max(50),
                projectile_speed: self.main_cannon_speed,
                gravity_scale: 1.0,
                splash_radius: self.main_cannon_splash_radius,
                splash_damage: if self.main_cannon_splash_radius > 0.0 {
                    self.main_cannon_damage
                } else {
                    0
                },
                burst_count: 1,
                burst_interval_ms: DEFAULT_BURST_INTERVAL_MS,
                clip_size: 0,
                reload_ms: self.main_cannon_reload_ms.max(50),
                spread_deg: 0.0,
                heat_per_shot: 0,
                cool_per_sec: 0.0,
                fire_sound: None,
            }),
            "top_mg" if self.top_mg_damage > 0 => Some(DynamicVehicleWeaponSpec {
                slot: "top_mg".to_owned(),
                weapon_ref: None,
                fire_mode: VehicleWeaponFireMode::Hitscan,
                pivot_offset: self.top_mg_pivot_offset,
                muzzle_offset: Vec3::new(28.0, 0.0, 0.0),
                muzzle_tag: None,
                slew_deg_per_sec: self.top_mg_slew_deg_per_sec,
                damage: self.top_mg_damage,
                fire_interval_ms: self.top_mg_fire_interval_ms.max(20),
                projectile_speed: 0.0,
                gravity_scale: 1.0,
                splash_radius: 0.0,
                splash_damage: 0,
                burst_count: 1,
                burst_interval_ms: DEFAULT_BURST_INTERVAL_MS,
                clip_size: 0,
                reload_ms: 0,
                spread_deg: 0.0,
                heat_per_shot: self.top_mg_heat_per_shot,
                cool_per_sec: self.top_mg_cool_per_sec,
                fire_sound: None,
            }),
            _ => None,
        }
    }

    /// Resolve the weapon slot name bound to `seats[seat_index]`, falling back to legacy role
    /// defaults (`DriverGunner -> "main_cannon"`, `Gunner -> "top_mg"`).
    #[must_use]
    pub fn seat_weapon_slot(&self, seat_index: u8) -> Option<&str> {
        let seat = self.seats.get(usize::from(seat_index))?;
        if let Some(slot) = seat.weapon_slot.as_deref() {
            return Some(slot);
        }
        match seat.role {
            SeatRole::DriverGunner if self.main_cannon_damage > 0 => Some("main_cannon"),
            SeatRole::Gunner if self.top_mg_damage > 0 => Some("top_mg"),
            _ => None,
        }
    }

    /// Resolve the runtime [`DynamicVehicleWeaponSpec`] controlled by `seats[seat_index]`.
    #[must_use]
    pub fn seat_weapon(&self, seat_index: u8) -> Option<DynamicVehicleWeaponSpec> {
        let slot = self.seat_weapon_slot(seat_index)?;
        self.weapon_for_slot(slot)
    }

    /// Returns `true` when `seats[seat_index]` fires through the generalized custom weapon path
    /// (`[[weapons.custom]]`, non-default extended `main_cannon`/`top_mg` parameters, or a
    /// non-legacy role-to-slot binding).
    #[must_use]
    pub fn seat_uses_custom_weapon(&self, seat_index: u8) -> bool {
        let Some(seat) = self.seats.get(usize::from(seat_index)) else {
            return false;
        };
        let Some(slot) = self.seat_weapon_slot(seat_index) else {
            return false;
        };
        if self.custom_weapons.iter().any(|w| w.slot == slot) {
            return true;
        }
        !matches!(
            (seat.role, slot),
            (SeatRole::DriverGunner, "main_cannon") | (SeatRole::Gunner, "top_mg")
        )
    }

    /// Borrow a lightweight zero-allocation view for [`super::chassis`].
    #[must_use]
    pub(super) fn as_chassis_ref(&self) -> ChassisSpecRef<'_> {
        let driver_pitch = self.seats.first().map(|s| SeatPitchRange {
            pitch_min_deg: s.pitch_min_deg,
            pitch_max_deg: s.pitch_max_deg,
            yaw_min_deg: s.yaw_min_deg,
            yaw_max_deg: s.yaw_max_deg,
        });
        let gunner_pitch = self
            .seats
            .iter()
            .skip(1)
            .find(|s| s.role == SeatRole::Gunner)
            .or_else(|| self.seats.get(1))
            .map(|s| SeatPitchRange {
                pitch_min_deg: s.pitch_min_deg,
                pitch_max_deg: s.pitch_max_deg,
                yaw_min_deg: s.yaw_min_deg,
                yaw_max_deg: s.yaw_max_deg,
            });
        let has_gunner_custom = self
            .seats
            .iter()
            .any(|s| s.role == SeatRole::Gunner && s.weapon_slot.is_some());
        ChassisSpecRef {
            class: self.class,
            buoyancy: self.buoyancy,
            hull_mins: self.hull_mins,
            hull_maxs: self.hull_maxs,
            ground_clearance: self.ground_clearance,
            deck_height: self.deck_height,
            superstructure_half_length: self.superstructure_half_length,
            suspension_probes: &self.suspension_probes,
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
            has_top_mg: self.top_mg_damage > 0 || has_gunner_custom,
            top_mg_on_turret: self.top_mg_attached_to_turret(),
            top_mg_slew_deg_per_sec: self.top_mg_slew_deg_per_sec,
            driver_pitch,
            gunner_pitch,
        }
    }
}

/// Compute the world Z-up muzzle origin and unit direction for any seat's bound weapon slot,
/// respecting seat pitch/yaw traverse limits and turret attachment.
#[must_use]
pub fn vehicle_seat_weapon_muzzle_with_spec(
    state: &VehicleMoveState,
    spec: &DynamicVehicleSpec,
    seat_index: u8,
    aim_angles: Vec3,
) -> Option<(Vec3, Vec3)> {
    let seat = spec.seats.get(usize::from(seat_index))?;
    let weapon = spec.seat_weapon(seat_index)?;
    if weapon.slot == "main_cannon" && spec.main_cannon_damage > 0 {
        return vehicle_cannon_muzzle_with_spec(state, spec);
    }
    if weapon.slot == "top_mg" && spec.top_mg_damage > 0 {
        return vehicle_top_mg_muzzle_with_spec(state, spec);
    }

    let attached_turret = seat.attached_to_turret && spec.turret_slew_deg_per_sec > 0.0;
    let pivot = if attached_turret {
        let turret_world =
            vehicle_local_to_world(state.origin, state.hull_angles, spec.turret_pivot_local);
        let turret_angles = Vec3::new(state.hull_angles.x, state.turret_yaw, state.hull_angles.z);
        vehicle_local_to_world(turret_world, turret_angles, weapon.pivot_offset)
    } else {
        vehicle_local_to_world(state.origin, state.hull_angles, weapon.pivot_offset)
    };

    let base_yaw = if attached_turret {
        state.turret_yaw
    } else {
        state.hull_angles.y
    };
    let raw_pitch = if aim_angles.x.is_finite() {
        aim_angles.x
    } else {
        0.0
    };
    let raw_yaw = if aim_angles.y.is_finite() {
        aim_angles.y
    } else {
        base_yaw
    };
    let pitch = raw_pitch.clamp(seat.pitch_min_deg, seat.pitch_max_deg);
    let yaw = match (seat.yaw_min_deg, seat.yaw_max_deg) {
        (Some(lo), Some(hi)) => {
            let rel = shortest_deg_delta(base_yaw, raw_yaw).clamp(lo, hi);
            normalize_deg_360(base_yaw + rel)
        }
        _ => normalize_deg_360(raw_yaw),
    };
    let (fwd, right, up) = angle_vectors(Vec3::new(pitch, yaw, 0.0));
    let left = -right;
    let muzzle = pivot
        + fwd * weapon.muzzle_offset.x
        + left * weapon.muzzle_offset.y
        + up * weapon.muzzle_offset.z;
    let dir = fwd.normalize_or_zero();
    if muzzle.is_finite() && dir.is_finite() && dir.length_squared() > 1e-4 {
        Some((muzzle, dir))
    } else {
        None
    }
}

impl VehicleDefinition {
    /// Parse and strictly validate an untrusted `vehicles/<name>.vehicle.toml` string.
    ///
    /// Enforces byte size caps, schema version, finite bounded numeric values, seat limits,
    /// weapon slot consistency, and sanitized relative VFS paths so untrusted PK3 data can never
    /// panic or OOM.
    ///
    /// # Errors
    /// Returns [`VehicleDefError`] describing the first syntax or validation failure.
    pub fn parse_toml(input: &str) -> Result<Self, VehicleDefError> {
        if input.len() > MAX_VEHICLE_DEF_BYTES {
            return Err(VehicleDefError::TooLarge {
                bytes: input.len(),
                max: MAX_VEHICLE_DEF_BYTES,
            });
        }
        let mut def: Self =
            toml::from_str(input).map_err(|e| VehicleDefError::Parse(e.to_string()))?;
        def.name = normalize_vehicle_name(&def.name);
        def.display_name = def.display_name.trim().to_owned();
        def.validate()?;
        Ok(def)
    }

    /// Validate all fields of this definition against untrusted-input bounds.
    ///
    /// # Errors
    /// Returns [`VehicleDefError::Validation`] if any field is out of range or malformed.
    pub fn validate(&self) -> Result<(), VehicleDefError> {
        if self.schema_version != VEHICLE_DEF_SCHEMA_VERSION {
            return Err(VehicleDefError::Validation(format!(
                "unsupported schema_version {} (expected {VEHICLE_DEF_SCHEMA_VERSION})",
                self.schema_version
            )));
        }
        validate_vehicle_name(&self.name).map_err(VehicleDefError::Validation)?;
        if self.display_name.is_empty()
            || self.display_name.len() > MAX_VEHICLE_DISPLAY_NAME_LEN
            || !self
                .display_name
                .bytes()
                .all(|b| b.is_ascii_graphic() || b == b' ')
        {
            return Err(VehicleDefError::Validation(format!(
                "display_name must be 1..={MAX_VEHICLE_DISPLAY_NAME_LEN} printable ASCII chars"
            )));
        }

        if let Some(archetype) = self.archetype.as_deref()
            && VehicleType::parse(archetype).is_none()
        {
            return Err(VehicleDefError::Validation(format!(
                "archetype '{archetype}' must be \"tank\" or \"transport_truck\""
            )));
        }
        if let Some(role) = self.role.as_deref() {
            validate_vehicle_name(role)
                .map_err(|e| VehicleDefError::Validation(format!("role: {e}")))?;
        }

        validate_hull(&self.hull).map_err(VehicleDefError::Validation)?;
        validate_handling(&self.handling).map_err(VehicleDefError::Validation)?;
        if let Some(buoyancy) = &self.buoyancy {
            validate_buoyancy(buoyancy).map_err(VehicleDefError::Validation)?;
        }
        validate_suspension(&self.suspension).map_err(VehicleDefError::Validation)?;
        validate_health(&self.health).map_err(VehicleDefError::Validation)?;
        validate_weapons(&self.weapons).map_err(VehicleDefError::Validation)?;
        validate_seats(&self.seats, &self.weapons).map_err(VehicleDefError::Validation)?;
        validate_render(&self.render).map_err(VehicleDefError::Validation)?;
        validate_audio(&self.audio).map_err(VehicleDefError::Validation)?;
        validate_effects(&self.effects).map_err(VehicleDefError::Validation)?;
        Ok(())
    }

    /// Convert this validated definition into a runtime [`DynamicVehicleSpec`].
    #[must_use]
    pub fn to_vehicle_spec(&self) -> DynamicVehicleSpec {
        to_vehicle_spec(self)
    }

    /// Effective engine audio profile (explicit `[audio] engine_profile`, or inferred from
    /// [`Self::class`]).
    #[must_use]
    pub const fn effective_audio_profile(&self) -> VehicleAudioProfile {
        match self.audio.engine_profile {
            Some(profile) => profile,
            None => match self.class {
                VehicleClass::Tracked => VehicleAudioProfile::Tank,
                VehicleClass::Wheeled | VehicleClass::Amphibious => VehicleAudioProfile::Truck,
                VehicleClass::Watercraft => VehicleAudioProfile::Generic,
            },
        }
    }
}

/// Convert any [`VehicleDefinition`] into a runtime [`DynamicVehicleSpec`] consumable by
/// [`super::vmove_with_spec`].
#[must_use]
pub fn to_vehicle_spec(def: &VehicleDefinition) -> DynamicVehicleSpec {
    let hull_mins = Vec3::from_array(def.hull.mins);
    let hull_maxs = Vec3::from_array(def.hull.maxs);
    let deck_height = def.hull.deck_height.unwrap_or(hull_maxs.z);
    let suspension_probes = def
        .suspension
        .probes
        .iter()
        .map(|&[x, y]| Vec2::new(x, y))
        .collect();

    let (
        turret_slew_deg_per_sec,
        turret_pivot_local,
        cannon_muzzle_offset,
        main_cannon_reload_ms,
        main_cannon_damage,
        main_cannon_splash_radius,
        main_cannon_speed,
    ) = match &def.weapons.main_cannon {
        Some(cannon) => (
            cannon.turret_slew_deg_per_sec,
            Vec3::from_array(cannon.turret_pivot_local),
            Vec3::from_array(cannon.muzzle_offset),
            cannon.reload_ms,
            cannon.damage,
            cannon.splash_radius,
            cannon.projectile_speed,
        ),
        None => (0.0, Vec3::ZERO, Vec3::ZERO, 0, 0, 0.0, 0.0),
    };

    let (
        top_mg_pivot_offset,
        top_mg_fire_interval_ms,
        top_mg_damage,
        top_mg_heat_per_shot,
        top_mg_cool_per_sec,
        top_mg_slew_deg_per_sec,
    ) = match &def.weapons.top_mg {
        Some(mg) => (
            Vec3::from_array(mg.pivot_offset),
            mg.fire_interval_ms,
            mg.damage,
            mg.heat_per_shot,
            mg.cool_per_sec,
            mg.slew_deg_per_sec,
        ),
        None => (Vec3::ZERO, 0, 0, 0, 0.0, DEFAULT_TOP_MG_SLEW_DEG_PER_SEC),
    };

    let seats = def
        .seats
        .iter()
        .enumerate()
        .map(|(idx, seat)| DynamicSeatSpec {
            index: idx as u8,
            label: seat.label.clone(),
            role: seat.role,
            tag_name: seat.attach_tag.clone(),
            local_offset: Vec3::from_array(seat.local_offset),
            eye_offset: Vec3::from_array(seat.eye_offset),
            exposed: seat.exposed,
            attached_to_turret: seat.attached_to_turret,
            can_fire_personal_weapon: seat.can_fire_personal_weapon,
            weapon_slot: seat.weapon_slot.clone(),
            pitch_min_deg: seat.pitch_min_deg,
            pitch_max_deg: seat.pitch_max_deg,
            yaw_min_deg: seat.yaw_min_deg,
            yaw_max_deg: seat.yaw_max_deg,
            exit_local_offset: Vec3::from_array(seat.exit_local_offset),
        })
        .collect();

    let mut custom_weapons = Vec::new();
    if let Some(cannon) = &def.weapons.main_cannon
        && cannon.has_extended_params()
    {
        let interval = resolve_fire_interval_ms(cannon.fire_interval_ms, cannon.rpm)
            .unwrap_or(cannon.reload_ms);
        let splash_damage = if cannon.splash_radius > 0.0 {
            cannon.splash_damage.unwrap_or(cannon.damage)
        } else {
            0
        };
        custom_weapons.push(DynamicVehicleWeaponSpec {
            slot: "main_cannon".to_owned(),
            weapon_ref: cannon.weapon_ref.clone(),
            fire_mode: cannon.fire_mode,
            pivot_offset: Vec3::from_array(cannon.turret_pivot_local),
            muzzle_offset: Vec3::from_array(cannon.muzzle_offset),
            muzzle_tag: cannon.muzzle_tag.clone(),
            slew_deg_per_sec: cannon.turret_slew_deg_per_sec,
            damage: cannon.damage,
            fire_interval_ms: interval,
            projectile_speed: cannon.projectile_speed,
            gravity_scale: cannon.gravity_scale,
            splash_radius: cannon.splash_radius,
            splash_damage,
            burst_count: cannon.burst_count,
            burst_interval_ms: cannon.burst_interval_ms,
            clip_size: cannon.clip_size,
            reload_ms: cannon.reload_ms,
            spread_deg: cannon.spread_deg,
            heat_per_shot: 0,
            cool_per_sec: 0.0,
            fire_sound: cannon.fire_sound.clone(),
        });
    }
    if let Some(mg) = &def.weapons.top_mg
        && mg.has_extended_params()
    {
        let interval = resolve_fire_interval_ms(None, mg.rpm).unwrap_or(mg.fire_interval_ms);
        let splash_damage = if mg.splash_radius > 0.0 {
            mg.splash_damage.unwrap_or(mg.damage)
        } else {
            0
        };
        custom_weapons.push(DynamicVehicleWeaponSpec {
            slot: "top_mg".to_owned(),
            weapon_ref: mg.weapon_ref.clone(),
            fire_mode: mg.fire_mode,
            pivot_offset: Vec3::from_array(mg.pivot_offset),
            muzzle_offset: Vec3::new(28.0, 0.0, 0.0),
            muzzle_tag: mg.muzzle_tag.clone(),
            slew_deg_per_sec: mg.slew_deg_per_sec,
            damage: mg.damage,
            fire_interval_ms: interval,
            projectile_speed: mg.projectile_speed,
            gravity_scale: mg.gravity_scale,
            splash_radius: mg.splash_radius,
            splash_damage,
            burst_count: mg.burst_count,
            burst_interval_ms: mg.burst_interval_ms,
            clip_size: mg.clip_size,
            reload_ms: mg.reload_ms,
            spread_deg: mg.spread_deg,
            heat_per_shot: mg.heat_per_shot,
            cool_per_sec: mg.cool_per_sec,
            fire_sound: mg.fire_sound.clone(),
        });
    }
    for custom in &def.weapons.custom {
        let interval = resolve_fire_interval_ms(custom.fire_interval_ms, custom.rpm)
            .unwrap_or(custom.reload_ms);
        let splash_damage = if custom.splash_radius > 0.0 {
            custom.splash_damage.unwrap_or(custom.damage)
        } else {
            0
        };
        custom_weapons.push(DynamicVehicleWeaponSpec {
            slot: custom.slot.clone(),
            weapon_ref: custom.weapon_ref.clone(),
            fire_mode: custom.fire_mode,
            pivot_offset: Vec3::from_array(custom.pivot_offset),
            muzzle_offset: Vec3::from_array(custom.muzzle_offset),
            muzzle_tag: custom.muzzle_tag.clone(),
            slew_deg_per_sec: custom.slew_deg_per_sec,
            damage: custom.damage,
            fire_interval_ms: interval,
            projectile_speed: custom.projectile_speed,
            gravity_scale: custom.gravity_scale,
            splash_radius: custom.splash_radius,
            splash_damage,
            burst_count: custom.burst_count,
            burst_interval_ms: custom.burst_interval_ms,
            clip_size: custom.clip_size,
            reload_ms: custom.reload_ms,
            spread_deg: custom.spread_deg,
            heat_per_shot: custom.heat_per_shot,
            cool_per_sec: custom.cool_per_sec,
            fire_sound: custom.fire_sound.clone(),
        });
    }

    let buoyancy = if def.class.can_float() {
        Some(def.buoyancy.unwrap_or_default())
    } else {
        None
    };

    let legacy_vehicle_type = match def.name.as_str() {
        "tank" => Some(VehicleType::Tank),
        "transport_truck" => Some(VehicleType::TransportTruck),
        _ => def.archetype.as_deref().and_then(VehicleType::parse),
    };

    DynamicVehicleSpec {
        name: def.name.clone(),
        display_name: def.display_name.clone(),
        class: def.class,
        legacy_vehicle_type,
        model_path: def.render.model_lod0.clone(),
        lod1_model_path: def
            .render
            .model_lod1
            .clone()
            .unwrap_or_else(|| def.render.model_lod0.clone()),
        hull_mins,
        hull_maxs,
        mass_kg: def.hull.mass_kg,
        ground_clearance: def.hull.ground_clearance,
        deck_height,
        superstructure_half_length: def.hull.superstructure_half_length,
        suspension_probes,
        suspension_sag: def.suspension.sag,
        suspension_travel: def.suspension.travel,
        suspension_droop: def.suspension.droop,
        suspension_damping: def.suspension.damping,
        tilt_rate: def.suspension.tilt_rate,
        body_pitch_per_g: def.suspension.body_pitch_per_g,
        body_roll_per_g: def.suspension.body_roll_per_g,
        max_climb_deg: def.handling.max_climb_deg,
        max_health: def.health.max_health,
        damage_multipliers: def.health.damage_multipliers,
        max_forward_speed: def.handling.max_forward_speed,
        max_reverse_speed: def.handling.max_reverse_speed,
        acceleration: def.handling.acceleration,
        brake_decel: def.handling.brake_decel,
        rolling_drag: def.handling.rolling_drag,
        lateral_grip: def.handling.lateral_grip,
        tracked: def.class.is_tracked(),
        turn_rate_deg_per_sec: def.handling.turn_rate_deg_per_sec,
        max_steer_angle_deg: def.handling.max_steer_angle_deg,
        wheel_radius: def.handling.wheel_radius,
        step_height: def.handling.step_height,
        turret_slew_deg_per_sec,
        turret_pivot_local,
        cannon_muzzle_offset,
        main_cannon_reload_ms,
        main_cannon_damage,
        main_cannon_splash_radius,
        main_cannon_speed,
        top_mg_pivot_offset,
        top_mg_fire_interval_ms,
        top_mg_damage,
        top_mg_heat_per_shot,
        top_mg_cool_per_sec,
        top_mg_slew_deg_per_sec,
        default_respawn_ms: def.health.default_respawn_ms,
        buoyancy,
        custom_weapons,
        seats,
    }
}

/// Normalize a vehicle name (trimmed ASCII lowercase).
#[must_use]
pub fn normalize_vehicle_name(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

/// Deterministic 64-bit FNV-1a content hash over normalized LF line endings for `sv_pure` parity.
#[must_use]
pub fn canonical_vehicle_def_hash(toml_str: &str) -> u64 {
    const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0100_0000_01b3;
    let mut hash = FNV_OFFSET_BASIS;
    let bytes = toml_str.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            i += 1;
            continue;
        }
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
        i += 1;
    }
    hash
}

/// Format [`canonical_vehicle_def_hash`] as 16 lowercase hex digits.
#[must_use]
pub fn format_vehicle_def_hash(toml_str: &str) -> String {
    format!("{:016x}", canonical_vehicle_def_hash(toml_str))
}

#[derive(Debug, Clone)]
struct RegistryEntry {
    id: VehicleDefId,
    def: VehicleDefinition,
    spec: DynamicVehicleSpec,
    content_hash: u64,
}

/// Runtime registry mapping vehicle names and stable [`VehicleDefId`]s to validated
/// [`VehicleDefinition`] + [`DynamicVehicleSpec`] records.
///
/// Built-in IDs are always pinned:
/// - `VehicleDefId(0)` -> `"tank"`
/// - `VehicleDefId(1)` -> `"transport_truck"`
#[derive(Debug, Clone)]
pub struct VehicleDefRegistry {
    entries: BTreeMap<VehicleDefId, RegistryEntry>,
    by_name: BTreeMap<String, VehicleDefId>,
    next_id: u16,
}

impl Default for VehicleDefRegistry {
    fn default() -> Self {
        Self::with_builtins()
    }
}

impl VehicleDefRegistry {
    /// Construct a registry pre-populated with built-in `tank` (`0`) and `transport_truck` (`1`).
    #[must_use]
    pub fn with_builtins() -> Self {
        let mut reg = Self {
            entries: BTreeMap::new(),
            by_name: BTreeMap::new(),
            next_id: 0,
        };
        let tank_id = reg
            .register_from_toml(BUILTIN_TANK_VEHICLE_TOML)
            .expect("built-in tank.vehicle.toml must be valid");
        debug_assert_eq!(tank_id, VehicleDefId::TANK);
        let truck_id = reg
            .register_from_toml(BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML)
            .expect("built-in transport_truck.vehicle.toml must be valid");
        debug_assert_eq!(truck_id, VehicleDefId::TRANSPORT_TRUCK);
        reg
    }

    /// Parse, validate, and register a `.vehicle.toml` definition, returning its assigned
    /// [`VehicleDefId`].
    ///
    /// # Errors
    /// Returns [`VehicleDefError`] on invalid TOML, duplicate name, or capacity overflow.
    pub fn register_from_toml(&mut self, toml_str: &str) -> Result<VehicleDefId, VehicleDefError> {
        let def = VehicleDefinition::parse_toml(toml_str)?;
        let hash = canonical_vehicle_def_hash(toml_str);
        self.register_with_hash(def, hash)
    }

    /// Register a pre-validated [`VehicleDefinition`], assigning the next sequential
    /// [`VehicleDefId`].
    ///
    /// # Errors
    /// Returns [`VehicleDefError`] if validation fails, the name already exists, or the registry
    /// is full.
    pub fn register(
        &mut self,
        mut def: VehicleDefinition,
    ) -> Result<VehicleDefId, VehicleDefError> {
        def.name = normalize_vehicle_name(&def.name);
        def.display_name = def.display_name.trim().to_owned();
        def.validate()?;
        let hash = canonical_vehicle_def_hash(&def.name);
        self.register_with_hash(def, hash)
    }

    /// Register a definition at an explicit server-assigned [`VehicleDefId`] (used by clients
    /// synchronizing definitions from network configstrings).
    ///
    /// # Errors
    /// Returns [`VehicleDefError`] if validation fails, `id` is out of range, or `id`/`name`
    /// collides with an existing entry.
    pub fn register_with_id(
        &mut self,
        id: VehicleDefId,
        mut def: VehicleDefinition,
        content_hash: u64,
    ) -> Result<(), VehicleDefError> {
        if usize::from(id.0) >= MAX_VEHICLE_DEFS {
            return Err(VehicleDefError::CapacityExceeded {
                max: MAX_VEHICLE_DEFS,
            });
        }
        def.name = normalize_vehicle_name(&def.name);
        def.display_name = def.display_name.trim().to_owned();
        def.validate()?;
        if self.entries.contains_key(&id) {
            return Err(VehicleDefError::DuplicateId(id));
        }
        if self.by_name.contains_key(&def.name) {
            return Err(VehicleDefError::DuplicateName(def.name));
        }
        if self.entries.len() >= MAX_VEHICLE_DEFS {
            return Err(VehicleDefError::CapacityExceeded {
                max: MAX_VEHICLE_DEFS,
            });
        }
        let spec = to_vehicle_spec(&def);
        let name = def.name.clone();
        self.entries.insert(
            id,
            RegistryEntry {
                id,
                def,
                spec,
                content_hash,
            },
        );
        self.by_name.insert(name, id);
        if id.0 >= self.next_id {
            self.next_id = id.0.saturating_add(1);
        }
        Ok(())
    }

    fn register_with_hash(
        &mut self,
        def: VehicleDefinition,
        content_hash: u64,
    ) -> Result<VehicleDefId, VehicleDefError> {
        if self.by_name.contains_key(&def.name) {
            return Err(VehicleDefError::DuplicateName(def.name));
        }
        while self.entries.contains_key(&VehicleDefId(self.next_id))
            && usize::from(self.next_id) < MAX_VEHICLE_DEFS
        {
            self.next_id = self.next_id.saturating_add(1);
        }
        if usize::from(self.next_id) >= MAX_VEHICLE_DEFS || self.entries.len() >= MAX_VEHICLE_DEFS {
            return Err(VehicleDefError::CapacityExceeded {
                max: MAX_VEHICLE_DEFS,
            });
        }
        let id = VehicleDefId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        let spec = to_vehicle_spec(&def);
        let name = def.name.clone();
        self.entries.insert(
            id,
            RegistryEntry {
                id,
                def,
                spec,
                content_hash,
            },
        );
        self.by_name.insert(name, id);
        Ok(id)
    }

    /// Number of registered vehicle definitions.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no definitions are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Look up a [`VehicleDefinition`] by its [`VehicleDefId`].
    #[must_use]
    pub fn get(&self, id: VehicleDefId) -> Option<&VehicleDefinition> {
        self.entries.get(&id).map(|e| &e.def)
    }

    /// Look up the precomputed [`DynamicVehicleSpec`] by [`VehicleDefId`].
    #[must_use]
    pub fn get_spec(&self, id: VehicleDefId) -> Option<&DynamicVehicleSpec> {
        self.entries.get(&id).map(|e| &e.spec)
    }

    /// Look up the canonical 64-bit content hash for `id`.
    #[must_use]
    pub fn content_hash(&self, id: VehicleDefId) -> Option<u64> {
        self.entries.get(&id).map(|e| e.content_hash)
    }

    /// Resolve a vehicle name (case-insensitive; supports legacy `"truck"` alias for
    /// `"transport_truck"` unless a custom `"truck"` definition was registered).
    #[must_use]
    pub fn id_by_name(&self, raw_name: &str) -> Option<VehicleDefId> {
        let key = normalize_vehicle_name(raw_name);
        if let Some(&id) = self.by_name.get(&key) {
            return Some(id);
        }
        if key == "truck" {
            return self.by_name.get("transport_truck").copied();
        }
        None
    }

    /// Look up `(VehicleDefId, &VehicleDefinition)` by normalized name.
    #[must_use]
    pub fn get_by_name(&self, raw_name: &str) -> Option<(VehicleDefId, &VehicleDefinition)> {
        let id = self.id_by_name(raw_name)?;
        self.entries.get(&id).map(|e| (e.id, &e.def))
    }

    /// Look up `(VehicleDefId, &DynamicVehicleSpec)` by normalized name.
    #[must_use]
    pub fn get_spec_by_name(&self, raw_name: &str) -> Option<(VehicleDefId, &DynamicVehicleSpec)> {
        let id = self.id_by_name(raw_name)?;
        self.entries.get(&id).map(|e| (e.id, &e.spec))
    }

    /// Resolve a `vehicle_spawn` `vehicle_role` (e.g. `"tank"`) for `team` (#172).
    ///
    /// Picks, in order: the lowest-ID definition declaring that `role` for `team`; the lowest-ID
    /// definition declaring the `role` with no `team`; then the definition named like the role
    /// (`"tank"`, `"transport_truck"`). `"truck"` aliases the `"transport_truck"` role. Map
    /// definitions are registered before the stock team definitions, so a map's own
    /// `role`/`team` vehicle wins.
    #[must_use]
    pub fn resolve_role(
        &self,
        raw_role: &str,
        team: Option<VehicleFaction>,
    ) -> Option<VehicleDefId> {
        let role = normalize_vehicle_name(raw_role);
        if role.is_empty() {
            return None;
        }
        let find = |role: &str, want_team: Option<VehicleFaction>| {
            self.entries
                .values()
                .find(|e| e.def.role.as_deref() == Some(role) && e.def.team == want_team)
                .map(|e| e.id)
        };
        let lookup = |role: &str| {
            team.and_then(|t| find(role, Some(t)))
                .or_else(|| find(role, None))
        };
        lookup(role.as_str())
            .or_else(|| {
                (role == "truck")
                    .then(|| lookup("transport_truck"))
                    .flatten()
            })
            .or_else(|| self.id_by_name(&role))
    }

    /// Convert any [`VehicleDefinition`] into a [`DynamicVehicleSpec`].
    #[must_use]
    pub fn to_vehicle_spec(&self, def: &VehicleDefinition) -> DynamicVehicleSpec {
        to_vehicle_spec(def)
    }

    /// Iterate over all registered definitions in ascending [`VehicleDefId`] order.
    pub fn iter(
        &self,
    ) -> impl Iterator<Item = (VehicleDefId, &VehicleDefinition, &DynamicVehicleSpec)> {
        self.entries.values().map(|e| (e.id, &e.def, &e.spec))
    }
}

fn default_schema_version() -> u32 {
    VEHICLE_DEF_SCHEMA_VERSION
}

fn default_mass_kg() -> f32 {
    3_500.0
}

fn default_body_pitch_per_g() -> f32 {
    4.0
}

fn default_body_roll_per_g() -> f32 {
    3.0
}

fn default_one() -> f32 {
    1.0
}

fn default_respawn_ms() -> i32 {
    30_000
}

fn default_true() -> bool {
    true
}

fn default_top_mg_slew() -> f32 {
    DEFAULT_TOP_MG_SLEW_DEG_PER_SEC
}

fn default_fire_mode_projectile() -> VehicleWeaponFireMode {
    VehicleWeaponFireMode::Projectile
}

fn default_fire_mode_hitscan() -> VehicleWeaponFireMode {
    VehicleWeaponFireMode::Hitscan
}

fn default_burst_count() -> u8 {
    1
}

fn default_burst_interval_ms() -> i32 {
    DEFAULT_BURST_INTERVAL_MS
}

fn default_custom_reload_ms() -> i32 {
    DEFAULT_CUSTOM_RELOAD_MS
}

fn default_buoyancy_draft() -> f32 {
    DEFAULT_BUOYANCY_DRAFT
}

fn default_water_max_speed() -> f32 {
    DEFAULT_WATER_MAX_SPEED
}

fn default_water_accel() -> f32 {
    DEFAULT_WATER_ACCEL
}

fn default_water_turn_rate() -> f32 {
    DEFAULT_WATER_TURN_RATE
}

fn default_water_drag() -> f32 {
    DEFAULT_WATER_DRAG
}

fn default_buoyancy_stiffness() -> f32 {
    DEFAULT_BUOYANCY_STIFFNESS
}

fn resolve_fire_interval_ms(fire_interval_ms: Option<i32>, rpm: Option<f32>) -> Option<i32> {
    if let Some(ms) = fire_interval_ms {
        return Some(ms);
    }
    rpm.filter(|r| r.is_finite() && *r > 0.0)
        .map(|r| (60_000.0 / r).round().clamp(20.0, 60_000.0) as i32)
}

fn check_finite_range(name: &str, v: f32, min: f32, max: f32) -> Result<(), String> {
    if v.is_finite() && (min..=max).contains(&v) {
        Ok(())
    } else {
        Err(format!(
            "{name} must be finite and in {min}..={max}, got {v}"
        ))
    }
}

fn check_local_vec3(name: &str, v: [f32; 3]) -> Result<(), String> {
    for (axis, val) in v.iter().enumerate() {
        if !val.is_finite() || !(-MAX_LOCAL_COORD..=MAX_LOCAL_COORD).contains(val) {
            return Err(format!(
                "{name}[{axis}] must be finite and within ±{MAX_LOCAL_COORD}, got {val}"
            ));
        }
    }
    Ok(())
}

/// Validate a normalized vehicle identifier (`1..=48` ASCII lowercase/digits/`_`/`-`, starting
/// with an ASCII alphanumeric character).
pub fn validate_vehicle_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > MAX_VEHICLE_NAME_LEN {
        return Err(format!(
            "name '{name}' must be 1..={MAX_VEHICLE_NAME_LEN} characters"
        ));
    }
    let bytes = name.as_bytes();
    if !bytes[0].is_ascii_lowercase() && !bytes[0].is_ascii_digit() {
        return Err(format!(
            "name '{name}' must start with a lowercase ASCII letter or digit"
        ));
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
    {
        return Err(format!(
            "name '{name}' must contain only lowercase ASCII letters, digits, '_' or '-'"
        ));
    }
    Ok(())
}

/// Validate a sanitized relative `/`-separated VFS path inside a vehicle definition.
pub fn validate_vfs_path(field: &str, path: &str) -> Result<(), String> {
    if path.is_empty() || path.len() > MAX_VEHICLE_VFS_PATH_LEN {
        return Err(format!(
            "{field}: path '{path}' must be 1..={MAX_VEHICLE_VFS_PATH_LEN} bytes"
        ));
    }
    if !path.bytes().all(|b| b.is_ascii_graphic() || b == b' ') {
        return Err(format!("{field}: path '{path}' must be printable ASCII"));
    }
    if path.contains('\\') || path.starts_with('/') || path.ends_with('/') || path.contains(':') {
        return Err(format!(
            "{field}: path '{path}' must be a relative '/'-separated VFS path"
        ));
    }
    if path
        .split('/')
        .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(format!(
            "{field}: path '{path}' must not contain empty, '.' or '..' segments"
        ));
    }
    Ok(())
}

fn has_any_ext_ci(path: &str, exts: &[&str]) -> bool {
    let lower = path.to_ascii_lowercase();
    exts.iter().any(|ext| lower.ends_with(ext))
}

fn validate_tag_name(field: &str, tag: &str) -> Result<(), String> {
    if tag.is_empty() || tag.len() > MAX_VEHICLE_TAG_LEN {
        return Err(format!(
            "{field}: '{tag}' must be 1..={MAX_VEHICLE_TAG_LEN} characters"
        ));
    }
    if !tag
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(format!(
            "{field}: '{tag}' must contain only ASCII letters, digits, '_', '-', or '.'"
        ));
    }
    Ok(())
}

fn validate_hull(hull: &VehicleHullDef) -> Result<(), String> {
    check_local_vec3("hull.mins", hull.mins)?;
    check_local_vec3("hull.maxs", hull.maxs)?;
    for axis in 0..3 {
        let extent = hull.maxs[axis] - hull.mins[axis];
        if !extent.is_finite() || !(MIN_HULL_EXTENT..=MAX_HULL_EXTENT).contains(&extent) {
            return Err(format!(
                "hull extent on axis {axis} ({extent}) must be in \
                 {MIN_HULL_EXTENT}..={MAX_HULL_EXTENT}"
            ));
        }
    }
    check_finite_range("hull.mass_kg", hull.mass_kg, MIN_MASS_KG, MAX_MASS_KG)?;
    let hull_height = hull.maxs[2] - hull.mins[2];
    check_finite_range(
        "hull.ground_clearance",
        hull.ground_clearance,
        0.0,
        (hull_height - 4.0).clamp(0.0, 128.0),
    )?;
    if let Some(deck) = hull.deck_height {
        check_finite_range("hull.deck_height", deck, hull.mins[2], hull.maxs[2])?;
    }
    check_finite_range(
        "hull.superstructure_half_length",
        hull.superstructure_half_length,
        0.0,
        MAX_HULL_EXTENT * 0.5,
    )?;
    if hull.collision_boxes.len() > MAX_HULL_COLLISION_BOXES {
        return Err(format!(
            "hull.collision_boxes count {} exceeds max {MAX_HULL_COLLISION_BOXES}",
            hull.collision_boxes.len()
        ));
    }
    for (i, bx) in hull.collision_boxes.iter().enumerate() {
        check_local_vec3(&format!("hull.collision_boxes[{i}].mins"), bx.mins)?;
        check_local_vec3(&format!("hull.collision_boxes[{i}].maxs"), bx.maxs)?;
        for axis in 0..3 {
            let ext = bx.maxs[axis] - bx.mins[axis];
            if !ext.is_finite() || ext <= 0.0 || ext > MAX_HULL_EXTENT {
                return Err(format!(
                    "hull.collision_boxes[{i}] axis {axis} extent ({ext}) must be in \
                     (0, {MAX_HULL_EXTENT}]"
                ));
            }
        }
    }
    Ok(())
}

fn validate_handling(h: &VehicleHandlingDef) -> Result<(), String> {
    check_finite_range(
        "handling.max_forward_speed",
        h.max_forward_speed,
        1.0,
        2000.0,
    )?;
    check_finite_range(
        "handling.max_reverse_speed",
        h.max_reverse_speed,
        0.0,
        1000.0,
    )?;
    check_finite_range("handling.acceleration", h.acceleration, 1.0, 4000.0)?;
    check_finite_range("handling.brake_decel", h.brake_decel, 1.0, 4000.0)?;
    check_finite_range("handling.rolling_drag", h.rolling_drag, 0.0, 20.0)?;
    check_finite_range("handling.lateral_grip", h.lateral_grip, 0.0, 40.0)?;
    check_finite_range(
        "handling.turn_rate_deg_per_sec",
        h.turn_rate_deg_per_sec,
        1.0,
        360.0,
    )?;
    check_finite_range(
        "handling.max_steer_angle_deg",
        h.max_steer_angle_deg,
        0.0,
        75.0,
    )?;
    check_finite_range("handling.wheel_radius", h.wheel_radius, 1.0, 128.0)?;
    check_finite_range("handling.step_height", h.step_height, 0.0, 64.0)?;
    check_finite_range("handling.max_climb_deg", h.max_climb_deg, 1.0, 75.0)?;
    Ok(())
}

fn validate_suspension(s: &VehicleSuspensionDef) -> Result<(), String> {
    if !(MIN_SUSPENSION_PROBES..=MAX_SUSPENSION_PROBES).contains(&s.probes.len()) {
        return Err(format!(
            "suspension.probes count {} must be in \
             {MIN_SUSPENSION_PROBES}..={MAX_SUSPENSION_PROBES}",
            s.probes.len()
        ));
    }
    for (i, &[x, y]) in s.probes.iter().enumerate() {
        check_finite_range(
            &format!("suspension.probes[{i}][0]"),
            x,
            -MAX_LOCAL_COORD,
            MAX_LOCAL_COORD,
        )?;
        check_finite_range(
            &format!("suspension.probes[{i}][1]"),
            y,
            -MAX_LOCAL_COORD,
            MAX_LOCAL_COORD,
        )?;
    }
    check_finite_range("suspension.sag", s.sag, 1.0, 64.0)?;
    check_finite_range("suspension.travel", s.travel, 0.0, 64.0)?;
    check_finite_range("suspension.droop", s.droop, 0.0, 64.0)?;
    check_finite_range("suspension.damping", s.damping, 0.0, 4.0)?;
    check_finite_range("suspension.tilt_rate", s.tilt_rate, 0.1, 60.0)?;
    check_finite_range("suspension.body_pitch_per_g", s.body_pitch_per_g, 0.0, 30.0)?;
    check_finite_range("suspension.body_roll_per_g", s.body_roll_per_g, 0.0, 30.0)?;
    Ok(())
}

fn validate_health(h: &VehicleHealthDef) -> Result<(), String> {
    if !(1..=MAX_VEHICLE_HEALTH).contains(&h.max_health) {
        return Err(format!(
            "health.max_health ({}) must be in 1..={MAX_VEHICLE_HEALTH}",
            h.max_health
        ));
    }
    if !(1_000..=600_000).contains(&h.default_respawn_ms) {
        return Err(format!(
            "health.default_respawn_ms ({}) must be in 1000..=600000",
            h.default_respawn_ms
        ));
    }
    let m = &h.damage_multipliers;
    for (field, val) in [
        ("bullet", m.bullet),
        ("explosive", m.explosive),
        ("anti_tank", m.anti_tank),
        ("satchel", m.satchel),
        ("landmine", m.landmine),
        ("airstrike", m.airstrike),
        ("artillery", m.artillery),
        ("flamethrower", m.flamethrower),
    ] {
        check_finite_range(
            &format!("health.damage_multipliers.{field}"),
            val,
            0.0,
            10.0,
        )?;
    }
    Ok(())
}

fn validate_buoyancy(b: &VehicleBuoyancyDef) -> Result<(), String> {
    check_finite_range("buoyancy.draft", b.draft, 1.0, 256.0)?;
    check_finite_range("buoyancy.water_max_speed", b.water_max_speed, 1.0, 2_000.0)?;
    check_finite_range("buoyancy.water_accel", b.water_accel, 1.0, 4_000.0)?;
    check_finite_range("buoyancy.water_turn_rate", b.water_turn_rate, 1.0, 360.0)?;
    check_finite_range("buoyancy.water_drag", b.water_drag, 0.05, 20.0)?;
    check_finite_range(
        "buoyancy.buoyancy_stiffness",
        b.buoyancy_stiffness,
        1.0,
        120.0,
    )?;
    Ok(())
}

fn validate_sound_override(field: &str, path: &str) -> Result<(), String> {
    validate_vfs_path(field, path)?;
    if !has_any_ext_ci(path, &[".wav", ".ogg"]) {
        return Err(format!("{field}: '{path}' must end in .wav or .ogg"));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn validate_common_weapon_params(
    prefix: &str,
    fire_mode: VehicleWeaponFireMode,
    fire_interval_ms: Option<i32>,
    rpm: Option<f32>,
    projectile_speed: f32,
    gravity_scale: f32,
    splash_radius: f32,
    splash_damage: Option<i32>,
    burst_count: u8,
    burst_interval_ms: i32,
    clip_size: u16,
    spread_deg: f32,
    fire_sound: Option<&str>,
) -> Result<(), String> {
    if let Some(ms) = fire_interval_ms
        && !(20..=60_000).contains(&ms)
    {
        return Err(format!(
            "{prefix}.fire_interval_ms ({ms}) must be in 20..=60000"
        ));
    }
    if let Some(rate) = rpm {
        check_finite_range(&format!("{prefix}.rpm"), rate, 1.0, 3_000.0)?;
    }
    let min_speed = match fire_mode {
        VehicleWeaponFireMode::Projectile => 100.0,
        VehicleWeaponFireMode::Hitscan => 0.0,
    };
    check_finite_range(
        &format!("{prefix}.projectile_speed"),
        projectile_speed,
        min_speed,
        20_000.0,
    )?;
    check_finite_range(
        &format!("{prefix}.gravity_scale"),
        gravity_scale,
        0.0,
        MAX_WEAPON_GRAVITY_SCALE,
    )?;
    check_finite_range(
        &format!("{prefix}.splash_radius"),
        splash_radius,
        0.0,
        1024.0,
    )?;
    if let Some(sd) = splash_damage
        && !(0..=2_000).contains(&sd)
    {
        return Err(format!("{prefix}.splash_damage ({sd}) must be in 0..=2000"));
    }
    if !(1..=MAX_WEAPON_BURST_COUNT).contains(&burst_count) {
        return Err(format!(
            "{prefix}.burst_count ({burst_count}) must be in 1..={MAX_WEAPON_BURST_COUNT}"
        ));
    }
    if !(15..=5_000).contains(&burst_interval_ms) {
        let ms = burst_interval_ms;
        return Err(format!(
            "{prefix}.burst_interval_ms ({ms}) must be in 15..=5000"
        ));
    }
    if clip_size > MAX_WEAPON_CLIP_SIZE {
        return Err(format!(
            "{prefix}.clip_size ({clip_size}) must be in 0..={MAX_WEAPON_CLIP_SIZE}"
        ));
    }
    check_finite_range(
        &format!("{prefix}.spread_deg"),
        spread_deg,
        0.0,
        MAX_WEAPON_SPREAD_DEG,
    )?;
    if let Some(sound) = fire_sound {
        validate_sound_override(&format!("{prefix}.fire_sound"), sound)?;
    }
    Ok(())
}

fn validate_weapons(w: &VehicleWeaponsDef) -> Result<(), String> {
    if let Some(cannon) = &w.main_cannon {
        if let Some(wref) = &cannon.weapon_ref {
            validate_tag_name("weapons.main_cannon.weapon_ref", wref)?;
        }
        check_finite_range(
            "weapons.main_cannon.turret_slew_deg_per_sec",
            cannon.turret_slew_deg_per_sec,
            0.0,
            720.0,
        )?;
        check_local_vec3(
            "weapons.main_cannon.turret_pivot_local",
            cannon.turret_pivot_local,
        )?;
        check_local_vec3("weapons.main_cannon.muzzle_offset", cannon.muzzle_offset)?;
        if let Some(tag) = &cannon.muzzle_tag {
            validate_tag_name("weapons.main_cannon.muzzle_tag", tag)?;
        }
        if !(50..=60_000).contains(&cannon.reload_ms) {
            return Err(format!(
                "weapons.main_cannon.reload_ms ({}) must be in 50..=60000",
                cannon.reload_ms
            ));
        }
        if !(1..=2_000).contains(&cannon.damage) {
            return Err(format!(
                "weapons.main_cannon.damage ({}) must be in 1..=2000",
                cannon.damage
            ));
        }
        validate_common_weapon_params(
            "weapons.main_cannon",
            cannon.fire_mode,
            cannon.fire_interval_ms,
            cannon.rpm,
            cannon.projectile_speed,
            cannon.gravity_scale,
            cannon.splash_radius,
            cannon.splash_damage,
            cannon.burst_count,
            cannon.burst_interval_ms,
            cannon.clip_size,
            cannon.spread_deg,
            cannon.fire_sound.as_deref(),
        )?;
    }
    if let Some(mg) = &w.top_mg {
        if let Some(wref) = &mg.weapon_ref {
            validate_tag_name("weapons.top_mg.weapon_ref", wref)?;
        }
        check_local_vec3("weapons.top_mg.pivot_offset", mg.pivot_offset)?;
        if let Some(tag) = &mg.muzzle_tag {
            validate_tag_name("weapons.top_mg.muzzle_tag", tag)?;
        }
        if !(20..=10_000).contains(&mg.fire_interval_ms) {
            return Err(format!(
                "weapons.top_mg.fire_interval_ms ({}) must be in 20..=10000",
                mg.fire_interval_ms
            ));
        }
        if !(1..=500).contains(&mg.damage) {
            return Err(format!(
                "weapons.top_mg.damage ({}) must be in 1..=500",
                mg.damage
            ));
        }
        if mg.reload_ms != 0 && !(50..=60_000).contains(&mg.reload_ms) {
            return Err(format!(
                "weapons.top_mg.reload_ms ({}) must be 0 or in 50..=60000",
                mg.reload_ms
            ));
        }
        check_finite_range("weapons.top_mg.cool_per_sec", mg.cool_per_sec, 0.0, 1000.0)?;
        check_finite_range(
            "weapons.top_mg.slew_deg_per_sec",
            mg.slew_deg_per_sec,
            1.0,
            720.0,
        )?;
        validate_common_weapon_params(
            "weapons.top_mg",
            mg.fire_mode,
            None,
            mg.rpm,
            mg.projectile_speed,
            mg.gravity_scale,
            mg.splash_radius,
            mg.splash_damage,
            mg.burst_count,
            mg.burst_interval_ms,
            mg.clip_size,
            mg.spread_deg,
            mg.fire_sound.as_deref(),
        )?;
    }
    if w.custom.len() > MAX_CUSTOM_VEHICLE_WEAPONS {
        return Err(format!(
            "weapons.custom count {} exceeds max {MAX_CUSTOM_VEHICLE_WEAPONS}",
            w.custom.len()
        ));
    }
    let mut seen_slots = BTreeSet::new();
    for (idx, cw) in w.custom.iter().enumerate() {
        let prefix = format!("weapons.custom[{idx}]");
        validate_vehicle_name(&cw.slot).map_err(|e| format!("{prefix}.slot: {e}"))?;
        if matches!(cw.slot.as_str(), "main_cannon" | "top_mg") {
            return Err(format!(
                "{prefix}.slot '{}' is reserved for built-in [weapons.{}]",
                cw.slot, cw.slot
            ));
        }
        if !seen_slots.insert(cw.slot.as_str()) {
            return Err(format!(
                "{prefix}.slot '{}' duplicates an earlier custom weapon slot",
                cw.slot
            ));
        }
        if let Some(wref) = &cw.weapon_ref {
            validate_tag_name(&format!("{prefix}.weapon_ref"), wref)?;
        }
        check_local_vec3(&format!("{prefix}.pivot_offset"), cw.pivot_offset)?;
        check_local_vec3(&format!("{prefix}.muzzle_offset"), cw.muzzle_offset)?;
        if let Some(tag) = &cw.muzzle_tag {
            validate_tag_name(&format!("{prefix}.muzzle_tag"), tag)?;
        }
        check_finite_range(
            &format!("{prefix}.slew_deg_per_sec"),
            cw.slew_deg_per_sec,
            0.0,
            720.0,
        )?;
        if !(1..=2_000).contains(&cw.damage) {
            return Err(format!(
                "{prefix}.damage ({}) must be in 1..=2000",
                cw.damage
            ));
        }
        if !(50..=60_000).contains(&cw.reload_ms) {
            return Err(format!(
                "{prefix}.reload_ms ({}) must be in 50..=60000",
                cw.reload_ms
            ));
        }
        check_finite_range(
            &format!("{prefix}.cool_per_sec"),
            cw.cool_per_sec,
            0.0,
            1000.0,
        )?;
        validate_common_weapon_params(
            &prefix,
            cw.fire_mode,
            cw.fire_interval_ms,
            cw.rpm,
            cw.projectile_speed,
            cw.gravity_scale,
            cw.splash_radius,
            cw.splash_damage,
            cw.burst_count,
            cw.burst_interval_ms,
            cw.clip_size,
            cw.spread_deg,
            cw.fire_sound.as_deref(),
        )?;
    }
    Ok(())
}

fn validate_seats(seats: &[VehicleSeatDef], weapons: &VehicleWeaponsDef) -> Result<(), String> {
    if seats.is_empty() || seats.len() > MAX_VEHICLE_SEATS {
        return Err(format!(
            "seats count {} must be in 1..={MAX_VEHICLE_SEATS}",
            seats.len()
        ));
    }
    if !seats[0].role.is_driver() {
        return Err("seats[0] must have role 'driver' or 'driver_gunner'".to_owned());
    }
    for (idx, seat) in seats.iter().enumerate() {
        if idx > 0 && seat.role.is_driver() {
            return Err(format!(
                "seats[{idx}] cannot have a driver role (only seats[0] drives)"
            ));
        }
        if seat.label.trim().is_empty()
            || seat.label.len() > 48
            || !seat
                .label
                .bytes()
                .all(|b| b.is_ascii_graphic() || b == b' ')
        {
            return Err(format!(
                "seats[{idx}].label must be 1..=48 printable ASCII characters"
            ));
        }
        validate_tag_name(&format!("seats[{idx}].attach_tag"), &seat.attach_tag)?;
        check_local_vec3(&format!("seats[{idx}].local_offset"), seat.local_offset)?;
        check_local_vec3(&format!("seats[{idx}].eye_offset"), seat.eye_offset)?;
        check_local_vec3(
            &format!("seats[{idx}].exit_local_offset"),
            seat.exit_local_offset,
        )?;
        check_finite_range(
            &format!("seats[{idx}].pitch_min_deg"),
            seat.pitch_min_deg,
            -89.0,
            89.0,
        )?;
        check_finite_range(
            &format!("seats[{idx}].pitch_max_deg"),
            seat.pitch_max_deg,
            -89.0,
            89.0,
        )?;
        if seat.pitch_min_deg > seat.pitch_max_deg {
            return Err(format!(
                "seats[{idx}] pitch_min_deg ({}) > pitch_max_deg ({})",
                seat.pitch_min_deg, seat.pitch_max_deg
            ));
        }
        match (seat.yaw_min_deg, seat.yaw_max_deg) {
            (Some(lo), Some(hi)) => {
                check_finite_range(&format!("seats[{idx}].yaw_min_deg"), lo, -180.0, 180.0)?;
                check_finite_range(&format!("seats[{idx}].yaw_max_deg"), hi, -180.0, 180.0)?;
                if lo > hi {
                    return Err(format!(
                        "seats[{idx}] yaw_min_deg ({lo}) > yaw_max_deg ({hi})"
                    ));
                }
            }
            (None, None) => {}
            _ => {
                return Err(format!(
                    "seats[{idx}] yaw_min_deg and yaw_max_deg must both be set or both omitted"
                ));
            }
        }
        if let Some(slot) = &seat.weapon_slot {
            match slot.as_str() {
                "main_cannon" => {
                    if weapons.main_cannon.is_none() {
                        return Err(format!(
                            "seats[{idx}].weapon_slot references 'main_cannon', which is not \
                             defined under [weapons.main_cannon]"
                        ));
                    }
                }
                "top_mg" => {
                    if weapons.top_mg.is_none() {
                        return Err(format!(
                            "seats[{idx}].weapon_slot references 'top_mg', which is not defined \
                             under [weapons.top_mg]"
                        ));
                    }
                }
                other => {
                    if !weapons.custom.iter().any(|cw| cw.slot == other) {
                        return Err(format!(
                            "seats[{idx}].weapon_slot '{other}' is unknown (expected \
                             'main_cannon', 'top_mg', or a [[weapons.custom]] slot)"
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

fn validate_model_path(field: &str, path: &str) -> Result<(), String> {
    validate_vfs_path(field, path)?;
    if !has_any_ext_ci(path, &[".glb", ".md3"]) {
        return Err(format!("{field}: '{path}' must end in .glb or .md3"));
    }
    Ok(())
}

fn validate_render(r: &VehicleRenderDef) -> Result<(), String> {
    validate_model_path("render.model_lod0", &r.model_lod0)?;
    if let Some(rig) = r.stock_rig.as_deref()
        && r.stock_rig_type().is_none()
    {
        return Err(format!(
            "render.stock_rig '{rig}' must be \"churchill\" or \"opel_blitz\""
        ));
    }
    for (field, opt) in [
        ("render.model_lod1", &r.model_lod1),
        ("render.damaged_model", &r.damaged_model),
        ("render.stock_hull_allies", &r.stock_hull_allies),
        ("render.stock_hull_axis", &r.stock_hull_axis),
        ("render.stock_turret_allies", &r.stock_turret_allies),
        ("render.stock_turret_axis", &r.stock_turret_axis),
        ("render.stock_damaged_axis", &r.stock_damaged_axis),
    ] {
        if let Some(path) = opt {
            validate_model_path(field, path)?;
        }
    }
    for (field, opt) in [
        ("render.hull_node", &r.hull_node),
        ("render.turret_node", &r.turret_node),
        ("render.barrel_node", &r.barrel_node),
        ("render.top_mg_node", &r.top_mg_node),
    ] {
        if let Some(node) = opt {
            validate_tag_name(field, node)?;
        }
    }
    for (field, nodes) in [
        ("render.track_nodes", &r.track_nodes),
        ("render.wheel_nodes", &r.wheel_nodes),
        ("render.steerable_wheel_nodes", &r.steerable_wheel_nodes),
    ] {
        if nodes.len() > MAX_VEHICLE_NODE_NAMES {
            return Err(format!(
                "{field} count {} exceeds max {MAX_VEHICLE_NODE_NAMES}",
                nodes.len()
            ));
        }
        for (i, node) in nodes.iter().enumerate() {
            validate_tag_name(&format!("{field}[{i}]"), node)?;
        }
    }
    Ok(())
}

fn validate_audio(a: &VehicleAudioDef) -> Result<(), String> {
    for (field, opt) in [
        ("audio.idle_loop", &a.idle_loop),
        ("audio.move_loop", &a.move_loop),
        ("audio.rev_up", &a.rev_up),
        ("audio.rev_down", &a.rev_down),
        ("audio.track_or_tyre_loop", &a.track_or_tyre_loop),
        ("audio.turret_start", &a.turret_start),
        ("audio.turret_spin", &a.turret_spin),
        ("audio.turret_stop", &a.turret_stop),
        ("audio.weapon_fire", &a.weapon_fire),
        ("audio.main_weapon_fire", &a.main_weapon_fire),
        ("audio.mg_fire", &a.mg_fire),
        ("audio.mg_overheat", &a.mg_overheat),
        ("audio.destruction", &a.destruction),
        ("audio.suspension_thump", &a.suspension_thump),
        ("audio.horn", &a.horn),
    ] {
        if let Some(path) = opt {
            validate_sound_override(field, path)?;
        }
    }
    Ok(())
}

fn validate_effects(e: &VehicleEffectsDef) -> Result<(), String> {
    for (field, opt) in [
        ("effects.exhaust", &e.exhaust),
        ("effects.damaged_smoke", &e.damaged_smoke),
        ("effects.critical_fire", &e.critical_fire),
        ("effects.destruction", &e.destruction),
        ("effects.main_muzzle", &e.main_muzzle),
        ("effects.mg_muzzle", &e.mg_muzzle),
    ] {
        if let Some(path) = opt {
            validate_vfs_path(field, path)?;
            if !has_any_ext_ci(path, &[".etgfx"]) {
                return Err(format!("{field}: '{path}' must end in .etgfx"));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vehicle::{TANK_SPEC, TRANSPORT_TRUCK_SPEC};

    fn assert_spec_matches_static(dynamic: &DynamicVehicleSpec, expected: &VehicleSpec) {
        assert_eq!(dynamic.display_name, expected.display_name);
        assert_eq!(dynamic.model_path, expected.model_path);
        assert_eq!(dynamic.lod1_model_path, expected.lod1_model_path);
        assert_eq!(dynamic.hull_mins, expected.hull_mins);
        assert_eq!(dynamic.hull_maxs, expected.hull_maxs);
        assert_eq!(dynamic.ground_clearance, expected.ground_clearance);
        assert_eq!(dynamic.deck_height, expected.deck_height);
        assert_eq!(
            dynamic.superstructure_half_length,
            expected.superstructure_half_length
        );
        assert_eq!(
            dynamic.suspension_probes.as_slice(),
            expected.suspension_probes
        );
        assert_eq!(dynamic.suspension_sag, expected.suspension_sag);
        assert_eq!(dynamic.suspension_travel, expected.suspension_travel);
        assert_eq!(dynamic.suspension_droop, expected.suspension_droop);
        assert_eq!(dynamic.suspension_damping, expected.suspension_damping);
        assert_eq!(dynamic.tilt_rate, expected.tilt_rate);
        assert_eq!(dynamic.body_pitch_per_g, expected.body_pitch_per_g);
        assert_eq!(dynamic.body_roll_per_g, expected.body_roll_per_g);
        assert_eq!(dynamic.max_climb_deg, expected.max_climb_deg);
        assert_eq!(dynamic.max_health, expected.max_health);
        assert_eq!(dynamic.max_forward_speed, expected.max_forward_speed);
        assert_eq!(dynamic.max_reverse_speed, expected.max_reverse_speed);
        assert_eq!(dynamic.acceleration, expected.acceleration);
        assert_eq!(dynamic.brake_decel, expected.brake_decel);
        assert_eq!(dynamic.rolling_drag, expected.rolling_drag);
        assert_eq!(dynamic.lateral_grip, expected.lateral_grip);
        assert_eq!(dynamic.tracked, expected.tracked);
        assert_eq!(
            dynamic.turn_rate_deg_per_sec,
            expected.turn_rate_deg_per_sec
        );
        assert_eq!(dynamic.max_steer_angle_deg, expected.max_steer_angle_deg);
        assert_eq!(dynamic.wheel_radius, expected.wheel_radius);
        assert_eq!(dynamic.step_height, expected.step_height);
        assert_eq!(
            dynamic.turret_slew_deg_per_sec,
            expected.turret_slew_deg_per_sec
        );
        assert_eq!(dynamic.turret_pivot_local, expected.turret_pivot_local);
        assert_eq!(dynamic.cannon_muzzle_offset, expected.cannon_muzzle_offset);
        assert_eq!(
            dynamic.main_cannon_reload_ms,
            expected.main_cannon_reload_ms
        );
        assert_eq!(dynamic.main_cannon_damage, expected.main_cannon_damage);
        assert_eq!(
            dynamic.main_cannon_splash_radius,
            expected.main_cannon_splash_radius
        );
        assert_eq!(dynamic.main_cannon_speed, expected.main_cannon_speed);
        assert_eq!(dynamic.top_mg_pivot_offset, expected.top_mg_pivot_offset);
        assert_eq!(
            dynamic.top_mg_fire_interval_ms,
            expected.top_mg_fire_interval_ms
        );
        assert_eq!(dynamic.top_mg_damage, expected.top_mg_damage);
        assert_eq!(dynamic.top_mg_heat_per_shot, expected.top_mg_heat_per_shot);
        assert_eq!(dynamic.top_mg_cool_per_sec, expected.top_mg_cool_per_sec);
        assert_eq!(dynamic.default_respawn_ms, expected.default_respawn_ms);
        assert_eq!(dynamic.seats.len(), expected.seats.len());
        for (got, exp) in dynamic.seats.iter().zip(expected.seats) {
            assert_eq!(got.index, exp.index);
            assert_eq!(got.label, exp.label);
            assert_eq!(got.role, exp.role);
            assert_eq!(got.tag_name, exp.tag_name);
            assert_eq!(got.local_offset, exp.local_offset);
            assert_eq!(got.eye_offset, exp.eye_offset);
            assert_eq!(got.exposed, exp.exposed);
            assert_eq!(got.attached_to_turret, exp.attached_to_turret);
            assert_eq!(got.can_fire_personal_weapon, exp.can_fire_personal_weapon);
            assert_eq!(got.pitch_min_deg, exp.pitch_min_deg);
            assert_eq!(got.pitch_max_deg, exp.pitch_max_deg);
            assert_eq!(got.exit_local_offset, exp.exit_local_offset);
        }
    }

    #[test]
    fn builtin_tank_and_truck_tomls_match_static_specs_bit_identically() {
        let reg = VehicleDefRegistry::with_builtins();
        assert_eq!(reg.len(), 2);
        assert_eq!(reg.id_by_name("tank"), Some(VehicleDefId::TANK));
        assert_eq!(reg.id_by_name("TANK"), Some(VehicleDefId::TANK));
        assert_eq!(
            reg.id_by_name("transport_truck"),
            Some(VehicleDefId::TRANSPORT_TRUCK)
        );
        assert_eq!(reg.id_by_name("truck"), Some(VehicleDefId::TRANSPORT_TRUCK));

        let tank_spec = reg.get_spec(VehicleDefId::TANK).expect("tank spec");
        assert_spec_matches_static(tank_spec, &TANK_SPEC);

        let truck_spec = reg
            .get_spec(VehicleDefId::TRANSPORT_TRUCK)
            .expect("truck spec");
        assert_spec_matches_static(truck_spec, &TRANSPORT_TRUCK_SPEC);
    }

    #[test]
    fn custom_jeep_definition_parses_and_registers_with_custom_id() {
        let jeep_toml = r#"
schema_version = 1
name = "Willys_Jeep"
display_name = "Willys MB Jeep"
class = "wheeled"

[hull]
mins = [-68.0, -34.0, 0.0]
maxs = [68.0, 34.0, 56.0]
mass_kg = 1100.0
ground_clearance = 14.0
deck_height = 56.0
collision_boxes = [
    { mins = [-64.0, -32.0, 14.0], maxs = [64.0, 32.0, 52.0] },
]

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
body_pitch_per_g = 5.0
body_roll_per_g = 6.0

[health]
max_health = 180
default_respawn_ms = 20000

[health.damage_multipliers]
bullet = 0.5
explosive = 1.25
anti_tank = 2.0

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
label = "Passenger"
role = "passenger"
attach_tag = "tag_seat_pass_1"
local_offset = [6.0, -14.0, 24.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
can_fire_personal_weapon = true
pitch_min_deg = -75.0
pitch_max_deg = 60.0
exit_local_offset = [10.0, -58.0, 0.0]

[[seats]]
label = "Rear MG"
role = "gunner"
attach_tag = "tag_seat_mg"
local_offset = [-36.0, 0.0, 36.0]
eye_offset = [0.0, 0.0, 28.0]
exposed = true
weapon_slot = "top_mg"
pitch_min_deg = -50.0
pitch_max_deg = 20.0
yaw_min_deg = -120.0
yaw_max_deg = 120.0
exit_local_offset = [-96.0, 0.0, 0.0]

[weapons.top_mg]
weapon_ref = "browning"
pivot_offset = [-24.0, 0.0, 52.0]
muzzle_tag = "tag_muzzle_mg"
fire_interval_ms = 90
damage = 18
heat_per_shot = 10
cool_per_sec = 70.0
slew_deg_per_sec = 210.0

[render]
model_lod0 = "models/vehicles/jeep_lod0.glb"
model_lod1 = "models/vehicles/jeep_lod1.glb"
damaged_model = "models/vehicles/jeep_wreck.glb"
hull_node = "hull"
top_mg_node = "rear_mg"
wheel_nodes = ["wheel_fl", "wheel_fr", "wheel_rl", "wheel_rr"]
steerable_wheel_nodes = ["wheel_fl", "wheel_fr"]

[audio]
engine_profile = "truck"
idle_loop = "sound/vehicles/truck/truck_idle.wav"
move_loop = "sound/vehicles/truck/truck_move.wav"
has_gears = true

[effects]
exhaust = "effects/vehicles/jeep_exhaust.etgfx"
damaged_smoke = "effects/vehicles/jeep_smoke.etgfx"
destruction = "effects/vehicles/jeep_boom.etgfx"
"#;
        let mut reg = VehicleDefRegistry::with_builtins();
        let id = reg.register_from_toml(jeep_toml).expect("register jeep");
        assert_eq!(id, VehicleDefId(2));
        assert_eq!(id.to_wire_modelindex(), Some(3));
        assert_eq!(VehicleDefId::from_wire_modelindex(3), Some(id));
        assert_eq!(id.to_vehicle_type(), None);

        let (found_id, def) = reg.get_by_name("willys_jeep").expect("lookup jeep");
        assert_eq!(found_id, id);
        assert_eq!(def.name, "willys_jeep");
        assert_eq!(def.seats.len(), 3);
        assert_eq!(def.seats[2].yaw_min_deg, Some(-120.0));
        assert_eq!(def.seats[2].yaw_max_deg, Some(120.0));

        let spec = reg.get_spec(id).expect("jeep spec");
        assert!(!spec.tracked);
        assert_eq!(spec.max_forward_speed, 540.0);
        assert_eq!(spec.top_mg_damage, 18);
        assert_eq!(spec.top_mg_slew_deg_per_sec, 210.0);
        assert_eq!(spec.main_cannon_damage, 0);

        // Duplicate name rejected.
        assert!(matches!(
            reg.register_from_toml(jeep_toml),
            Err(VehicleDefError::DuplicateName(ref n)) if n == "willys_jeep"
        ));
    }

    #[test]
    fn rejects_malicious_and_out_of_bounds_vehicle_tomls() {
        // Oversized payload rejected before TOML parse (OOM guard).
        let huge = " ".repeat(MAX_VEHICLE_DEF_BYTES + 1);
        assert!(matches!(
            VehicleDefinition::parse_toml(&huge),
            Err(VehicleDefError::TooLarge { .. })
        ));

        let mutate = |old: &str, new: &str| {
            let patched = BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML.replace(old, new);
            assert_ne!(
                patched, BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML,
                "pattern '{old}' missing"
            );
            VehicleDefinition::parse_toml(&patched)
        };

        // Unsupported schema version.
        assert!(mutate("schema_version = 1", "schema_version = 99").is_err());
        // NaN / Inf floats.
        assert!(mutate("max_forward_speed = 420.0", "max_forward_speed = nan").is_err());
        assert!(mutate("acceleration = 270.0", "acceleration = inf").is_err());
        // Out-of-bounds speed & health (> 1023 wire cap).
        assert!(mutate("max_forward_speed = 420.0", "max_forward_speed = 99999.0").is_err());
        assert!(mutate("max_health = 300", "max_health = 5000").is_err());
        assert!(mutate("max_health = 300", "max_health = 0").is_err());
        // Path traversal in model path.
        assert!(
            mutate(
                "model_lod0 = \"models/vehicles/transport_truck_lod0.glb\"",
                "model_lod0 = \"../../etc/passwd.glb\""
            )
            .is_err()
        );
        // Backslash / invalid model extension.
        assert!(
            mutate(
                "model_lod0 = \"models/vehicles/transport_truck_lod0.glb\"",
                "model_lod0 = \"models/vehicles/bad.exe\""
            )
            .is_err()
        );
        // Inverted hull bounds.
        assert!(mutate("mins = [-140.0, -58.0, 0.0]", "mins = [200.0, -58.0, 0.0]").is_err());
        // Too few suspension probes (< 3).
        assert!(
            mutate(
                "probes = [\n    [99.0, 42.0],\n    [99.0, -42.0],\n    \
                 [-71.0, 44.0],\n    [-71.0, -44.0],\n]",
                "probes = [[10.0, 10.0], [-10.0, -10.0]]"
            )
            .is_err()
        );
        // Seat 0 not a driver.
        assert!(mutate("role = \"driver\"", "role = \"passenger\"").is_err());
        // More than MAX_VEHICLE_SEATS (8) seats.
        let mut nine_seats = BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML.to_owned();
        for extra in 7..=8 {
            nine_seats.push_str(&format!(
                "\n[[seats]]\nlabel = \"Extra {extra}\"\nrole = \"passenger\"\n\
                 attach_tag = \"tag_extra_{extra}\"\nlocal_offset = [-90.0, 0.0, 38.0]\n\
                 eye_offset = [0.0, 0.0, 28.0]\npitch_min_deg = -45.0\npitch_max_deg = 45.0\n\
                 exit_local_offset = [-180.0, 0.0, 0.0]\n"
            ));
        }
        assert!(VehicleDefinition::parse_toml(&nine_seats).is_err());
        // Weapon slot pointing at nonexistent weapon.
        assert!(
            mutate(
                "role = \"driver\"",
                "role = \"driver_gunner\"\nweapon_slot = \"main_cannon\""
            )
            .is_err()
        );
        // Invalid .etgfx extension.
        let bad_fx = format!(
            "{BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML}\n[effects]\nexhaust = \"effects/smoke.txt\"\n"
        );
        assert!(VehicleDefinition::parse_toml(&bad_fx).is_err());
    }

    #[test]
    fn stock_team_definitions_parse_and_resolve_per_team_roles() {
        let mut reg = VehicleDefRegistry::with_builtins();
        for (name, toml) in STOCK_TEAM_VEHICLE_DEFS {
            let def = VehicleDefinition::parse_toml(toml).expect("stock team def parses");
            assert_eq!(def.name, name);
            assert!(def.team.is_some(), "{name} declares a team");
            assert_eq!(
                stock_team_vehicle_def_toml(&format!("vehicles/{name}.vehicle.toml")),
                Some(toml)
            );
            reg.register_from_toml(toml)
                .expect("register stock team def");
        }
        assert_eq!(
            stock_team_vehicle_def_toml("vehicles/tank.vehicle.toml"),
            None
        );
        assert_eq!(stock_team_vehicle_def_toml("allied_tank"), None);

        let id = |name: &str| reg.id_by_name(name).expect("registered");
        let (allied_tank, axis_tank) = (id("allied_tank"), id("axis_tank"));
        let (allied_truck, axis_truck) = (id("allied_truck"), id("axis_truck"));
        assert!(allied_tank.0 >= VehicleDefId::FIRST_CUSTOM_ID);

        let allies = Some(VehicleFaction::Allies);
        let axis = Some(VehicleFaction::Axis);
        assert_eq!(reg.resolve_role("tank", allies), Some(allied_tank));
        assert_eq!(reg.resolve_role(" TANK ", axis), Some(axis_tank));
        assert_eq!(reg.resolve_role("tank", None), Some(VehicleDefId::TANK));
        assert_eq!(
            reg.resolve_role("transport_truck", allies),
            Some(allied_truck)
        );
        assert_eq!(reg.resolve_role("truck", axis), Some(axis_truck));
        assert_eq!(
            reg.resolve_role("truck", None),
            Some(VehicleDefId::TRANSPORT_TRUCK)
        );
        assert_eq!(reg.resolve_role("hovercraft", axis), None);

        // Same-archetype variants keep the built-in physics and gameplay bit-for-bit, aside from
        // per-model muzzle offsets and the shared Axis/Allies ±25° main-gun traverse limit and
        // fast independent roof MG slew rate.
        let base_tank = reg.get_spec(VehicleDefId::TANK).expect("tank").clone();
        let mut expected = base_tank.clone();
        expected.name = "allied_tank".to_owned();
        expected.display_name = "Churchill Tank".to_owned();
        let allied_spec = reg.get_spec(allied_tank).expect("allied tank spec");
        // Muzzle placement is tuned per model, so it stays out of the same-archetype comparison.
        expected.cannon_muzzle_offset = allied_spec.cannon_muzzle_offset;
        expected.seats[0].yaw_min_deg = Some(-25.0);
        expected.seats[0].yaw_max_deg = Some(25.0);
        expected.top_mg_slew_deg_per_sec = 720.0;
        assert_eq!(allied_spec, &expected);
        for truck in [allied_truck, axis_truck] {
            let spec = reg.get_spec(truck).expect("truck spec");
            let mut expected = reg
                .get_spec(VehicleDefId::TRANSPORT_TRUCK)
                .expect("transport_truck")
                .clone();
            expected.name.clone_from(&spec.name);
            expected.display_name.clone_from(&spec.display_name);
            assert_eq!(spec, &expected);
        }

        // The Jagdpanther keeps the tank's armour and weapons on its own hull and gun mount, and
        // shares the exact same ±25° main-gun traverse limit and independent roof MG settings as
        // the Allied Churchill.
        let jagd = reg.get_spec(axis_tank).expect("axis tank spec");
        assert_eq!(jagd.legacy_vehicle_type, Some(VehicleType::Tank));
        assert!(jagd.tracked);
        assert_eq!(jagd.max_health, base_tank.max_health);
        assert_eq!(jagd.main_cannon_damage, base_tank.main_cannon_damage);
        assert_eq!(jagd.seats.len(), base_tank.seats.len());
        assert_eq!(jagd.seats[0].yaw_min_deg, allied_spec.seats[0].yaw_min_deg);
        assert_eq!(jagd.seats[0].yaw_max_deg, allied_spec.seats[0].yaw_max_deg);
        assert_eq!(jagd.seats[0].yaw_min_deg, Some(-25.0));
        assert_eq!(jagd.seats[0].yaw_max_deg, Some(25.0));
        assert_eq!(jagd.seats[1].yaw_min_deg, None);
        assert_eq!(jagd.seats[1].yaw_max_deg, None);
        assert_eq!(allied_spec.seats[1].yaw_min_deg, None);
        assert_eq!(allied_spec.seats[1].yaw_max_deg, None);
        assert_eq!(
            jagd.top_mg_slew_deg_per_sec,
            allied_spec.top_mg_slew_deg_per_sec
        );
        assert_eq!(jagd.turret_pivot_local, Vec3::new(83.25, 0.0, 96.75));
        assert!(
            jagd.hull_maxs.x - jagd.hull_mins.x > base_tank.hull_maxs.x - base_tank.hull_mins.x
        );

        let render = |id| &reg.get(id).expect("def").render;
        assert_eq!(
            render(allied_tank).stock_rig_type(),
            Some(VehicleType::Tank)
        );
        assert_eq!(render(axis_tank).stock_rig_type(), None);
        assert_eq!(
            render(allied_truck).stock_rig_type(),
            Some(VehicleType::TransportTruck)
        );
        assert_ne!(
            render(allied_truck).stock_hull_allies,
            render(axis_truck).stock_hull_allies
        );
    }

    #[test]
    fn map_role_definitions_override_stock_team_vehicles() {
        let tiger = STOCK_AXIS_TANK_VEHICLE_TOML
            .replacen("name = \"axis_tank\"", "name = \"tiger\"", 1)
            .replacen(
                "display_name = \"Jagdpanther\"",
                "display_name = \"Tiger\"",
                1,
            );
        let mut reg = VehicleDefRegistry::with_builtins();
        let tiger_id = reg.register_from_toml(&tiger).expect("map tiger");
        for (_, toml) in STOCK_TEAM_VEHICLE_DEFS {
            reg.register_from_toml(toml).expect("stock team def");
        }
        assert_eq!(
            reg.resolve_role("tank", Some(VehicleFaction::Axis)),
            Some(tiger_id)
        );
        assert_eq!(
            reg.resolve_role("tank", Some(VehicleFaction::Allies)),
            reg.id_by_name("allied_tank")
        );
    }

    #[test]
    fn team_role_fields_are_validated() {
        let with = |extra: &str| {
            BUILTIN_TANK_VEHICLE_TOML.replacen(
                "class = \"tracked\"\n",
                &format!("class = \"tracked\"\n{extra}\n"),
                1,
            )
        };
        assert!(VehicleDefinition::parse_toml(&with("archetype = \"transport_truck\"")).is_ok());
        assert!(VehicleDefinition::parse_toml(&with("archetype = \"hovercraft\"")).is_err());
        assert!(VehicleDefinition::parse_toml(&with("role = \"Bad Role\"")).is_err());
        assert!(VehicleDefinition::parse_toml(&with("team = \"spectator\"")).is_err());
        let bad_rig = BUILTIN_TANK_VEHICLE_TOML.replacen(
            "[render]\n",
            "[render]\nstock_rig = \"sherman\"\n",
            1,
        );
        assert!(VehicleDefinition::parse_toml(&bad_rig).is_err());
    }

    #[test]
    fn canonical_hash_normalizes_crlf_line_endings() {
        let lf = "a = 1\nb = 2\n";
        let crlf = "a = 1\r\nb = 2\r\n";
        assert_eq!(
            canonical_vehicle_def_hash(lf),
            canonical_vehicle_def_hash(crlf)
        );
        assert_eq!(format_vehicle_def_hash(lf).len(), 16);
    }

    #[test]
    fn custom_weapons_audio_overrides_and_watercraft_parse_and_validate() {
        let boat_toml = r#"
schema_version = 1
name = "assault_boat"
display_name = "River Assault Boat"
class = "watercraft"

[hull]
mins = [-120.0, -48.0, 0.0]
maxs = [120.0, 48.0, 54.0]
mass_kg = 2800.0
ground_clearance = 8.0

[handling]
max_forward_speed = 120.0
max_reverse_speed = 60.0
acceleration = 90.0
brake_decel = 180.0
rolling_drag = 2.5
lateral_grip = 4.0
turn_rate_deg_per_sec = 48.0
max_steer_angle_deg = 25.0
wheel_radius = 12.0
step_height = 8.0
max_climb_deg = 12.0

[buoyancy]
draft = 20.0
water_max_speed = 360.0
water_accel = 210.0
water_turn_rate = 62.0
water_drag = 1.6
buoyancy_stiffness = 22.0

[suspension]
probes = [[88.0, 32.0], [88.0, -32.0], [-88.0, 32.0], [-88.0, -32.0]]
sag = 6.0
travel = 8.0
droop = 8.0
damping = 0.5
tilt_rate = 8.0

[health]
max_health = 320

[[seats]]
label = "Coxswain"
role = "driver_gunner"
attach_tag = "tag_seat_driver"
local_offset = [-48.0, 0.0, 26.0]
eye_offset = [0.0, 0.0, 26.0]
exposed = true
weapon_slot = "rocket_pod"
pitch_min_deg = -40.0
pitch_max_deg = 15.0
yaw_min_deg = -35.0
yaw_max_deg = 35.0
exit_local_offset = [-48.0, 72.0, 12.0]

[[seats]]
label = "Bow Gunner"
role = "gunner"
attach_tag = "tag_seat_bow_mg"
local_offset = [64.0, 0.0, 30.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
weapon_slot = "bow_autocannon"
pitch_min_deg = -45.0
pitch_max_deg = 20.0
yaw_min_deg = -75.0
yaw_max_deg = 75.0
exit_local_offset = [64.0, -72.0, 12.0]

[[weapons.custom]]
slot = "rocket_pod"
fire_mode = "projectile"
pivot_offset = [24.0, 0.0, 42.0]
muzzle_offset = [32.0, 0.0, 4.0]
muzzle_tag = "tag_muzzle_rocket"
slew_deg_per_sec = 90.0
damage = 140
fire_interval_ms = 1200
projectile_speed = 1600.0
gravity_scale = 0.35
splash_radius = 192.0
splash_damage = 120
burst_count = 3
burst_interval_ms = 140
clip_size = 6
reload_ms = 4000
spread_deg = 1.5
fire_sound = "sound/custom/rocket_salvo.wav"

[[weapons.custom]]
slot = "bow_autocannon"
fire_mode = "hitscan"
pivot_offset = [84.0, 0.0, 40.0]
muzzle_offset = [26.0, 0.0, 0.0]
slew_deg_per_sec = 220.0
damage = 28
rpm = 300.0
burst_count = 2
burst_interval_ms = 60
clip_size = 40
reload_ms = 2400
spread_deg = 0.8
fire_sound = "sound/custom/autocannon.ogg"

[render]
model_lod0 = "models/vehicles/assault_boat_lod0.glb"

[audio]
horn = "sound/custom/foghorn.wav"
revup = "sound/custom/boat_revup.wav"
revdown = "sound/custom/boat_revdown.wav"
turret_loop = "sound/custom/boat_turret.wav"
weapon_fire = "sound/custom/boat_gun.wav"
"#;

        let def = VehicleDefinition::parse_toml(boat_toml).expect("valid watercraft def");
        assert_eq!(def.class, VehicleClass::Watercraft);
        assert!(def.class.can_float());
        assert!(def.class.is_watercraft_only());
        assert_eq!(def.effective_audio_profile(), VehicleAudioProfile::Generic);
        assert_eq!(
            def.audio.rev_up.as_deref(),
            Some("sound/custom/boat_revup.wav")
        );
        assert_eq!(
            def.audio.rev_down.as_deref(),
            Some("sound/custom/boat_revdown.wav")
        );
        assert_eq!(
            def.audio.turret_spin.as_deref(),
            Some("sound/custom/boat_turret.wav")
        );
        assert_eq!(def.audio.horn.as_deref(), Some("sound/custom/foghorn.wav"));
        assert_eq!(
            def.audio.effective_main_weapon_fire(),
            Some("sound/custom/boat_gun.wav")
        );

        let spec = def.to_vehicle_spec();
        let buoy = spec.buoyancy.expect("watercraft has buoyancy");
        assert_eq!(buoy.draft, 20.0);
        assert_eq!(buoy.water_max_speed, 360.0);
        assert_eq!(spec.custom_weapons.len(), 2);

        let rocket = spec.seat_weapon(0).expect("seat 0 rocket pod");
        assert_eq!(rocket.slot, "rocket_pod");
        assert_eq!(rocket.fire_mode, VehicleWeaponFireMode::Projectile);
        assert_eq!(rocket.gravity_scale, 0.35);
        assert_eq!(rocket.splash_damage, 120);
        assert_eq!(rocket.burst_count, 3);
        assert_eq!(rocket.clip_size, 6);
        assert!(spec.seat_uses_custom_weapon(0));

        let gun = spec.seat_weapon(1).expect("seat 1 bow autocannon");
        assert_eq!(gun.slot, "bow_autocannon");
        assert_eq!(gun.fire_mode, VehicleWeaponFireMode::Hitscan);
        assert_eq!(gun.fire_interval_ms, 200);
        assert_eq!(gun.burst_count, 2);
        assert!(spec.seat_uses_custom_weapon(1));

        // Muzzle helper clamps yaw to seat traverse limits (±35° around hull yaw 0°).
        let state = VehicleMoveState::spawn(VehicleType::TransportTruck, Vec3::ZERO, 0.0, 0);
        let aim = Vec3::new(0.0, 90.0, 0.0);
        let (muzzle, dir) =
            vehicle_seat_weapon_muzzle_with_spec(&state, &spec, 0, aim).expect("seat 0 muzzle");
        assert!(muzzle.x > 24.0);
        let yaw_deg = dir.y.atan2(dir.x).to_degrees();
        assert!(
            (yaw_deg - 35.0).abs() < 1e-2,
            "expected 35 deg, got {yaw_deg}"
        );

        // Amphibious class gets default [buoyancy] when omitted.
        let amph_toml = BUILTIN_TRANSPORT_TRUCK_VEHICLE_TOML
            .replacen("name = \"transport_truck\"", "name = \"dukw\"", 1)
            .replacen("class = \"wheeled\"", "class = \"amphibious\"", 1);
        let amph = VehicleDefinition::parse_toml(&amph_toml).expect("valid amphibious def");
        assert_eq!(amph.class, VehicleClass::Amphibious);
        assert!(amph.class.can_float() && amph.class.is_amphibious());
        let amph_spec = amph.to_vehicle_spec();
        assert_eq!(amph_spec.buoyancy, Some(VehicleBuoyancyDef::default()));
    }

    #[test]
    fn rejects_invalid_custom_weapons_buoyancy_and_audio_paths() {
        let base_boat = r#"
schema_version = 1
name = "test_craft"
display_name = "Test Craft"
class = "amphibious"

[hull]
mins = [-100.0, -40.0, 0.0]
maxs = [100.0, 40.0, 50.0]
ground_clearance = 10.0

[handling]
max_forward_speed = 300.0
max_reverse_speed = 100.0
acceleration = 200.0
brake_decel = 300.0
rolling_drag = 1.5
lateral_grip = 6.0
turn_rate_deg_per_sec = 60.0
wheel_radius = 14.0
step_height = 16.0
max_climb_deg = 25.0

[buoyancy]
draft = 16.0
water_max_speed = 260.0
water_accel = 150.0
water_turn_rate = 50.0
water_drag = 1.8
buoyancy_stiffness = 18.0

[suspension]
probes = [[70.0, 30.0], [70.0, -30.0], [-70.0, 30.0], [-70.0, -30.0]]
sag = 6.0
travel = 10.0
droop = 10.0
damping = 0.4
tilt_rate = 10.0

[health]
max_health = 250

[[seats]]
label = "Driver"
role = "driver_gunner"
attach_tag = "tag_seat_driver"
local_offset = [0.0, 0.0, 24.0]
eye_offset = [0.0, 0.0, 24.0]
weapon_slot = "mortar_tube"
pitch_min_deg = -45.0
pitch_max_deg = 10.0
exit_local_offset = [0.0, 64.0, 0.0]

[[weapons.custom]]
slot = "mortar_tube"
fire_mode = "projectile"
damage = 150
fire_interval_ms = 1000
projectile_speed = 1400.0
gravity_scale = 1.5
splash_radius = 200.0
burst_count = 2
burst_interval_ms = 100
clip_size = 4
reload_ms = 3000
spread_deg = 2.0
fire_sound = "sound/custom/mortar.wav"

[render]
model_lod0 = "models/vehicles/craft_lod0.glb"

[audio]
weapon_fire = "sound/custom/fire.wav"
"#;
        assert!(VehicleDefinition::parse_toml(base_boat).is_ok());

        let bad = |old: &str, new: &str| {
            let patched = base_boat.replace(old, new);
            assert_ne!(patched, base_boat, "missing pattern '{old}'");
            VehicleDefinition::parse_toml(&patched)
        };

        // Untrusted buoyancy bounds (NaN, Inf, negative, huge).
        assert!(bad("draft = 16.0", "draft = nan").is_err());
        assert!(bad("water_max_speed = 260.0", "water_max_speed = inf").is_err());
        assert!(bad("water_drag = 1.8", "water_drag = 0.0").is_err());
        assert!(bad("buoyancy_stiffness = 18.0", "buoyancy_stiffness = 999.0").is_err());

        // Untrusted weapon bounds.
        assert!(bad("gravity_scale = 1.5", "gravity_scale = -1.0").is_err());
        assert!(bad("gravity_scale = 1.5", "gravity_scale = 99.0").is_err());
        assert!(bad("projectile_speed = 1400.0", "projectile_speed = 50.0").is_err());
        assert!(bad("projectile_speed = 1400.0", "projectile_speed = 99999.0").is_err());
        assert!(bad("splash_radius = 200.0", "splash_radius = 5000.0").is_err());
        assert!(bad("burst_count = 2", "burst_count = 0").is_err());
        assert!(bad("burst_count = 2", "burst_count = 50").is_err());
        assert!(bad("burst_interval_ms = 100", "burst_interval_ms = 5").is_err());
        assert!(bad("clip_size = 4", "clip_size = 999").is_err());
        assert!(bad("spread_deg = 2.0", "spread_deg = 90.0").is_err());
        assert!(bad("fire_interval_ms = 1000", "fire_interval_ms = 5").is_err());
        assert!(bad("slot = \"mortar_tube\"", "slot = \"main_cannon\"").is_err());

        // Path traversal & invalid audio extension on weapon_fire / fire_sound.
        assert!(
            bad(
                "fire_sound = \"sound/custom/mortar.wav\"",
                "fire_sound = \"../secret.wav\""
            )
            .is_err()
        );
        assert!(
            bad(
                "fire_sound = \"sound/custom/mortar.wav\"",
                "fire_sound = \"sound/custom/mortar.mp3\""
            )
            .is_err()
        );
        assert!(
            bad(
                "weapon_fire = \"sound/custom/fire.wav\"",
                "weapon_fire = \"/etc/passwd.wav\""
            )
            .is_err()
        );
    }
}
