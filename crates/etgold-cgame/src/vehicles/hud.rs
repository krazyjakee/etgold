use etgold_net::{
    EntityState, PlayerState, VehicleNetState, decode_entity_vehicle_seat,
    decode_player_vehicle_seat,
};
use etgold_physics::{
    SeatRole, SeatWorldPose, VehicleType, shortest_deg_delta, vehicle_seat_world_transform,
    vehicle_spec,
};

use super::predictor::{interpolated_vehicle_move, net_state_to_vehicle_move};
use crate::interp::{InterpolatedEntity, find_entity_by_num, find_interpolated_by_num};

/// Conversion factor from id Tech 3 units/sec to km/h (`32 id units ≈ 1 meter`, `1 m/s = 3.6 km/h`).
const QUAKE_UNITS_PER_SEC_TO_KMH: f32 = 3.6 / 32.0;

/// Single seat entry displayed in the vehicle seat-status HUD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VehicleHudSeat {
    /// Zero-based seat index (`0..seat_count`).
    pub index: u8,
    /// Human-readable seat label (e.g. `"Driver / Cannon"`, `"Top MG"`, `"Bed L1"`).
    pub label: &'static str,
    /// Seat functional role.
    pub role: SeatRole,
    /// `true` if occupied by any player.
    pub occupied: bool,
    /// Client slot of the occupant, if occupied.
    pub occupant_client: Option<u8>,
    /// `true` if occupied by the local player.
    pub is_local_player: bool,
    /// `true` if the seat is externally exposed to small-arms fire.
    pub exposed: bool,
}

/// Pure-Rust vehicle HUD view-model populated from the latest snapshot for `etgold-client`.
#[derive(Debug, Clone, PartialEq)]
pub struct VehicleHudState {
    /// Networked vehicle entity number.
    pub vehicle_entity_num: i32,
    /// Vehicle archetype (`Tank` or `TransportTruck`).
    pub vehicle_type: VehicleType,
    /// Team affiliation (`0 = Neutral`, `1 = Axis`, `2 = Allies`).
    pub team_num: i32,
    /// Display name (e.g. `"Battle Tank"`, `"Transport Truck"`).
    pub display_name: &'static str,
    /// Zero-based seat occupied by the local player.
    pub local_seat_index: u8,
    /// Functional role of the local player's seat.
    pub local_seat_role: SeatRole,
    /// Current hull HP.
    pub health: i32,
    /// Maximum hull HP.
    pub max_health: i32,
    /// Normalized hull health in `0.0..=1.0`.
    pub health_fraction: f32,
    /// Forward/reverse speed in km/h (signed).
    pub speed_kmh: f32,
    /// Hull world yaw in degrees.
    pub hull_yaw_deg: f32,
    /// Turret world yaw in degrees (Tank).
    pub turret_yaw_deg: f32,
    /// Signed turret yaw relative to the hull (`-180..=180`, positive = left).
    pub turret_rel_yaw_deg: f32,
    /// `true` if this vehicle mounts a main cannon (Tank).
    pub has_main_cannon: bool,
    /// `true` when the main cannon is loaded and ready to fire.
    pub cannon_ready: bool,
    /// Normalized main cannon reload progress (`0.0..=1.0`, `1.0` = ready).
    pub cannon_reload_fraction: f32,
    /// Remaining main cannon reload seconds (`0.0` when ready).
    pub cannon_reload_remaining_secs: f32,
    /// `true` if this vehicle mounts a top MG (Tank).
    pub has_top_mg: bool,
    /// Normalized top-MG heat (`0.0..=1.0`).
    pub top_mg_heat_fraction: f32,
    /// `true` when the top MG is locked out from overheating.
    pub top_mg_overheated: bool,
    /// `true` when the vehicle is currently a destroyed wreck.
    pub destroyed: bool,
    /// Remaining seconds until respawn when destroyed (`0.0` when intact).
    pub respawn_remaining_secs: f32,
    /// `true` if the local player can fire personal weapons from their seat (truck passengers).
    pub can_fire_personal_weapon: bool,
    /// Ordered list of all seats on this vehicle.
    pub seats: Vec<VehicleHudSeat>,
}

/// Render pose of a remote player riding a vehicle: `None` when `player` is not seated,
/// `Some(None)` when their seat is inside an armoured hull (not drawn), otherwise the seat pose
/// on the interpolated vehicle in `rendered` (so crew never jitter against the moving hull).
#[must_use]
pub fn seated_crew_pose(
    player: &InterpolatedEntity,
    rendered: &[InterpolatedEntity],
) -> Option<Option<SeatWorldPose>> {
    let binding = decode_entity_vehicle_seat(&player.state)?;
    let vehicle = find_interpolated_by_num(rendered, binding.vehicle_entity_num)
        .and_then(interpolated_vehicle_move)?;
    let seat = vehicle_spec(vehicle.vehicle_type)
        .seats
        .get(usize::from(binding.seat_index))?;
    if !seat.exposed {
        return Some(None);
    }
    Some(vehicle_seat_world_transform(&vehicle, binding.seat_index))
}

/// Resolve a remote seated player's Z-up world [`SeatWorldPose`] from their parent vehicle entity
/// inside `entities`, avoiding passenger jitter or drift relative to moving hulls.
#[must_use]
pub fn resolve_seated_entity_pose(
    player_es: &EntityState,
    entities: &[EntityState],
) -> Option<SeatWorldPose> {
    let binding = decode_entity_vehicle_seat(player_es)?;
    let net = find_entity_by_num(entities, binding.vehicle_entity_num)
        .and_then(VehicleNetState::from_entity_state)?;
    let state = net_state_to_vehicle_move(&net, 0)?;
    vehicle_seat_world_transform(&state, binding.seat_index)
}

/// Build the pure-Rust [`VehicleHudState`] view-model for the local player if seated in a vehicle.
#[must_use]
pub fn build_vehicle_hud(
    ps: &PlayerState,
    entities: &[EntityState],
    server_time_ms: i32,
) -> Option<VehicleHudState> {
    let binding = decode_player_vehicle_seat(ps)?;
    let net = find_entity_by_num(entities, binding.vehicle_entity_num)
        .and_then(VehicleNetState::from_entity_state)?;
    let vehicle_type = VehicleType::from_wire_u8(net.vehicle_type_id)?;
    let spec = vehicle_spec(vehicle_type);
    let local_seat = spec.seats.get(usize::from(binding.seat_index))?;

    let max_health = net.max_health.max(spec.max_health).max(1);
    let health = net.health.clamp(0, max_health);
    let health_fraction = (health as f32 / max_health as f32).clamp(0.0, 1.0);

    let seats = spec
        .seats
        .iter()
        .map(|s| {
            let occ = net.occupants.get(usize::from(s.index)).copied().flatten();
            let is_local = s.index == binding.seat_index;
            VehicleHudSeat {
                index: s.index,
                label: s.label,
                role: s.role,
                occupied: occ.is_some() || is_local,
                occupant_client: occ,
                is_local_player: is_local,
                exposed: s.exposed,
            }
        })
        .collect();

    let respawn_remaining_secs = if net.destroyed && net.respawn_time > server_time_ms {
        ((net.respawn_time - server_time_ms) as f32) * 0.001
    } else {
        0.0
    };
    let cannon_ready = net.cannon_reload_byte == u8::MAX;
    let cannon_reload_remaining_secs = if !cannon_ready && net.cannon_ready_time > server_time_ms {
        ((net.cannon_ready_time - server_time_ms) as f32) * 0.001
    } else {
        0.0
    };

    Some(VehicleHudState {
        vehicle_entity_num: net.entity_num,
        vehicle_type,
        team_num: net.team_num,
        display_name: spec.display_name,
        local_seat_index: binding.seat_index,
        local_seat_role: local_seat.role,
        health,
        max_health,
        health_fraction,
        speed_kmh: net.forward_speed * QUAKE_UNITS_PER_SEC_TO_KMH,
        hull_yaw_deg: net.hull_angles.y,
        turret_yaw_deg: net.turret_yaw,
        turret_rel_yaw_deg: shortest_deg_delta(net.hull_angles.y, net.turret_yaw),
        has_main_cannon: spec.main_cannon_damage > 0,
        cannon_ready,
        cannon_reload_fraction: f32::from(net.cannon_reload_byte) / 255.0,
        cannon_reload_remaining_secs,
        has_top_mg: spec.top_mg_damage > 0,
        top_mg_heat_fraction: f32::from(net.top_mg_heat) / 255.0,
        top_mg_overheated: net.mg_overheated,
        destroyed: net.destroyed,
        respawn_remaining_secs,
        can_fire_personal_weapon: local_seat.can_fire_personal_weapon,
        seats,
    })
}
