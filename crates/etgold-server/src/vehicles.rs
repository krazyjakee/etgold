//! Server-authoritative Native drivable multi-crew vehicles game host.

mod combat;
mod defs;
/// Far-field gunfire / explosion / engine noise cues for native clients (#171).
mod far_noise;
/// Player hit volumes, hit regions and infantry antilag for hitscan.
mod hitbox;
mod host;
/// Crosshair `identifyClient` / `identifyClientHealth` (#173).
mod identify;
/// Mountable `misc_mg42` emplacements (S3); lives in `src/mg42.rs`.
#[path = "mg42.rs"]
pub mod mg42;
/// Objective popups, HQ voice lines, `CS_OID_*`, command-post charge bonus (#191).
mod objective_feedback;
/// `egw_objective` / cabinet glue (S2).
mod objective_hooks;
mod ordnance;
mod pads;
mod player;
mod spawns;
mod support;
#[cfg(test)]
mod tests;
mod vehicle_state;

pub use defs::LoadedVehicleDefs;
pub use host::NativeVehicleGameHost;
pub use player::{PC_ENGINEER, WP_PLIERS};
pub use spawns::{
    PlayerSpawnDef, VehicleSpawnDef, parse_player_spawns, parse_vehicle_spawns,
    parse_vehicle_spawns_with_registry,
};
pub use vehicle_state::{
    ServerVehicle, VEHICLE_ENTER_RADIUS, VEHICLE_ENTER_REACH, VEHICLE_ENTITY_BASE,
    VEHICLE_REPAIR_HP_PER_SEC, VEHICLE_REPAIR_RADIUS, VEHICLE_REPAIR_REACH,
    VEHICLE_WEAPON_MAX_RANGE, VehicleAntilagSample, VehicleSoundEvent, VehicleSoundKind,
};

pub(crate) use support::fire_support::artillery_range;

pub(in crate::vehicles) use etgold_bsp::parse_vec3;
#[cfg(test)]
pub(in crate::vehicles) use host::CS_CHARGETIMES;
pub(in crate::vehicles) use ordnance::{OrdnanceKind, PW_INVULNERABLE, means_of_death as mods};
#[cfg(test)]
pub(in crate::vehicles) use player::DEATH_RESPAWN_LOCK_MS;
pub(in crate::vehicles) use player::{
    HINT_BUILD, HINT_NONE, HitscanShot, clamp_i16, sync_pmove_weapon_state, weapon_slot,
};
pub(in crate::vehicles) use spawns::{parse_entity_blocks, parse_team};
pub(in crate::vehicles) use vehicle_state::{
    aabb_overlaps, encode_box_solid, hull_closest_point, ray_aabb_distance,
};
