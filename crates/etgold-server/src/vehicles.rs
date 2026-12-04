//! Server-authoritative Native drivable multi-crew vehicles & Tank Arena game host.

mod combat;
mod host;
mod ordnance;
mod player;
mod spawns;
mod support;
#[cfg(test)]
mod tests;
mod vehicle_state;

pub use host::NativeVehicleGameHost;
pub use player::{PC_ENGINEER, WP_PLIERS};
pub use spawns::{PlayerSpawnDef, VehicleSpawnDef, parse_player_spawns, parse_vehicle_spawns};
pub use vehicle_state::{
    ServerVehicle, VEHICLE_ENTER_RADIUS, VEHICLE_ENTER_REACH, VEHICLE_ENTITY_BASE,
    VEHICLE_REPAIR_HP_PER_SEC, VEHICLE_REPAIR_RADIUS, VEHICLE_REPAIR_REACH,
    VEHICLE_WEAPON_MAX_RANGE, VehicleAntilagSample, VehicleSoundEvent, VehicleSoundKind,
};

#[cfg(test)]
pub(in crate::vehicles) use host::CS_CHARGETIMES;
#[cfg(test)]
pub(in crate::vehicles) use player::PLAYER_RESPAWN_DELAY_MS;
pub(in crate::vehicles) use player::{clamp_i16, sync_pmove_weapon_state, weapon_slot};
pub(in crate::vehicles) use vehicle_state::{aabb_overlaps, hull_closest_point, ray_aabb_distance};
