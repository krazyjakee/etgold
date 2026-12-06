//! Data-driven vehicle definitions (`vehicles/<name>.vehicle.toml`) and runtime registry.
//!
//! Pure-Rust (Bevy-free) schema in native id Tech 3 **right-handed Z-up `f32`** Quake units so
//! custom maps can ship new vehicle archetypes (jeeps, halftracks, armoured cars, etc.) while
//! running the exact same deterministic [`super::vmove_with_spec`] physics on server and client.

mod registry;
mod schema;
mod spec;
mod validate;

#[cfg(test)]
mod tests;

use std::fmt;

use serde::{Deserialize, Serialize};

use super::VehicleType;

pub use registry::{
    VehicleDefRegistry, canonical_vehicle_def_hash, format_vehicle_def_hash, normalize_vehicle_name,
};
pub use schema::{
    VehicleAudioDef, VehicleAudioProfile, VehicleBuoyancyDef, VehicleCustomWeaponDef,
    VehicleDamageMultipliers, VehicleDefinition, VehicleEffectsDef, VehicleHandlingDef,
    VehicleHealthDef, VehicleHullBox, VehicleHullDef, VehicleMainCannonDef, VehicleRenderDef,
    VehicleSeatDef, VehicleSuspensionDef, VehicleTopMgDef, VehicleWeaponFireMode,
    VehicleWeaponsDef,
};
pub use spec::{
    DynamicSeatSpec, DynamicVehicleSpec, DynamicVehicleWeaponSpec, to_vehicle_spec,
    vehicle_seat_weapon_muzzle_with_spec,
};
pub use validate::{validate_vehicle_name, validate_vfs_path};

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

/// Stock Allied tank (`allied_tank`: stock W:ET Churchill) team definition.
pub const STOCK_ALLIED_TANK_VEHICLE_TOML: &str = include_str!("builtins/allied_tank.vehicle.toml");

/// Stock Axis tank (`axis_tank`: stock W:ET Jagdpanther) team definition.
pub const STOCK_AXIS_TANK_VEHICLE_TOML: &str = include_str!("builtins/axis_tank.vehicle.toml");

/// Stock Allied transport truck (`allied_truck`) team definition.
pub const STOCK_ALLIED_TRUCK_VEHICLE_TOML: &str =
    include_str!("builtins/allied_truck.vehicle.toml");

/// Stock Axis transport truck (`axis_truck`: stock W:ET Opel Blitz) team definition.
pub const STOCK_AXIS_TRUCK_VEHICLE_TOML: &str = include_str!("builtins/axis_truck.vehicle.toml");

/// Stock per-team vehicle definitions `(name, toml)`.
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
