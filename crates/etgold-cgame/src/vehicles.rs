//! Client-side (`etgold-cgame`) drivable vehicle prediction, seat-parented entity pose resolution,
//! camera calculation, and pure-Rust vehicle HUD view-model (issue #58 / plan §7b.3).
//!
//! Strictly pure Rust (Bevy-free) in native id Tech 3 **Z-up `f32`** Quake units.

use etgold_net::{
    EntityState, PlayerState, UserCmd, VehicleNetState, decode_entity_vehicle_seat,
    decode_player_vehicle_seat, short2angle,
};
use etgold_physics::{
    CollisionWorld, MASK_SOLID, SeatRole, SeatWorldPose, VehicleMoveInput, VehicleMoveState,
    VehicleType, VmoveConfig, angle_vectors, vehicle_seat_world_transform, vehicle_spec, vmove,
};
use glam::Vec3;

/// Conversion factor from id Tech 3 units/sec to km/h (`32 id units ≈ 1 meter`, `1 m/s = 3.6 km/h`).
const QUAKE_UNITS_PER_SEC_TO_KMH: f32 = 3.6 / 32.0;

/// Distance (Quake units) behind the vehicle in third-person chase camera mode.
const CHASE_CAM_BACK_DIST: f32 = 260.0;

/// Vertical elevation offset (Quake units) above the vehicle origin in third-person chase mode.
const CHASE_CAM_UP_OFFSET: f32 = 104.0;

/// Minimum reconciliation mismatch (Quake units) before snapping/smoothing driver prediction error.
const VEHICLE_PREDICT_SNAP_DIST: f32 = 192.0;

/// Camera perspective while seated in a Native drivable vehicle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum VehicleCameraMode {
    /// First-person seat/periscope/gunner optic view at the seat eye anchor.
    #[default]
    FirstPerson,
    /// Third-person chase camera trailing behind the vehicle (clipped against `CollisionWorld`).
    ThirdPerson,
}

/// Computed Z-up camera pose for a seated vehicle occupant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleCameraPose {
    /// Camera eye origin in id Tech 3 Z-up Quake units.
    pub origin: Vec3,
    /// Camera Euler angles `[pitch, yaw, roll]` in degrees.
    pub angles_deg: Vec3,
    /// Active camera mode.
    pub mode: VehicleCameraMode,
}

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
    /// `true` if this vehicle mounts a main cannon (Tank).
    pub has_main_cannon: bool,
    /// `true` when the main cannon is loaded and ready to fire.
    pub cannon_ready: bool,
    /// Normalized main cannon reload progress (`0.0..=1.0`, `1.0` = ready).
    pub cannon_reload_fraction: f32,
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

/// Convert a decoded [`VehicleNetState`] into a [`VehicleMoveState`] suitable for `bg_vmove`
/// prediction or seat-transform evaluation.
#[must_use]
pub fn net_state_to_vehicle_move(
    net: &VehicleNetState,
    command_time: i32,
) -> Option<VehicleMoveState> {
    let vehicle_type = VehicleType::from_wire_u8(net.vehicle_type_id)?;
    Some(VehicleMoveState {
        vehicle_type,
        command_time,
        origin: net.origin,
        velocity: net.velocity,
        hull_angles: net.hull_angles,
        turret_yaw: net.turret_yaw,
        turret_pitch: net.turret_pitch,
        top_mg_yaw: net.top_mg_yaw,
        top_mg_pitch: net.top_mg_pitch,
        wheel_spin_deg: net.wheel_spin_deg,
        steer_angle_deg: net.steer_angle_deg,
        grounded: true,
        ground_normal: Vec3::Z,
        destroyed: net.destroyed,
    })
}

/// Client-side vehicle predictor that replays unacknowledged driver `UserCmd`s through
/// [`etgold_physics::vmove`] against the client's [`CollisionWorld`].
#[derive(Debug, Clone, Default)]
pub struct ClientVehiclePredictor {
    last_vehicle_ent: Option<i32>,
    last_predicted_origin: Vec3,
    error_offset: Vec3,
    last_error_time: i32,
}

impl ClientVehiclePredictor {
    /// Create a fresh [`ClientVehiclePredictor`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear prediction reconciliation history (e.g. on map change or disembark).
    pub fn reset(&mut self) {
        self.last_vehicle_ent = None;
        self.last_predicted_origin = Vec3::ZERO;
        self.error_offset = Vec3::ZERO;
        self.last_error_time = 0;
    }

    /// Predict the local player's occupied vehicle state from the latest snapshot `ps` +
    /// `entities` and any unacknowledged `UserCmd`s (`cmd.server_time > ps.command_time`).
    ///
    /// - When the local player occupies a driver seat (`SeatRole::Driver` or
    ///   `SeatRole::DriverGunner`), replays unacknowledged commands through deterministic
    ///   [`vmove`] against `world` so driving feels instant and matches server authority.
    /// - For gunners and passengers, returns the authoritative vehicle state directly (with
    ///   client-responsive top-MG aim preview for Tank seat 1).
    pub fn predict_local_vehicle(
        &mut self,
        ps: &PlayerState,
        entities: &[EntityState],
        unacked_cmds: &[UserCmd],
        world: &dyn CollisionWorld,
        cfg: &VmoveConfig,
        cg_time: i32,
    ) -> Option<VehicleMoveState> {
        let Some(binding) = decode_player_vehicle_seat(ps) else {
            self.reset();
            return None;
        };

        let net = entities
            .iter()
            .find(|e| e.number == binding.vehicle_entity_num)
            .and_then(VehicleNetState::from_entity_state)?;
        let mut state = net_state_to_vehicle_move(&net, ps.command_time)?;
        let spec = vehicle_spec(state.vehicle_type);
        let seat = spec.seats.get(usize::from(binding.seat_index))?;

        if seat.role.is_driver() && !state.destroyed {
            for cmd in unacked_cmds {
                if cmd.server_time <= state.command_time {
                    continue;
                }
                let aim = Vec3::new(
                    short2angle(cmd.angles[0] as i16),
                    short2angle(cmd.angles[1] as i16),
                    short2angle(cmd.angles[2] as i16),
                );
                let input = VehicleMoveInput {
                    server_time: cmd.server_time,
                    forward_move: cmd.forward_move,
                    right_move: cmd.right_move,
                    up_move: cmd.up_move,
                    driver_aim_angles: aim,
                    has_driver: true,
                    top_gunner_aim_angles: None,
                };
                vmove(&mut state, &input, world, binding.vehicle_entity_num, cfg);
            }

            if self.last_vehicle_ent == Some(binding.vehicle_entity_num) {
                let delta = self.last_predicted_origin - state.origin;
                let err_len = delta.length();
                if err_len > VEHICLE_PREDICT_SNAP_DIST {
                    self.error_offset = Vec3::ZERO;
                } else if err_len > 0.25 {
                    let decay = ((cg_time - self.last_error_time).clamp(0, 100) as f32) / 100.0;
                    self.error_offset = self.error_offset * (1.0 - decay) + delta * 0.25;
                    self.last_error_time = cg_time;
                }
            } else {
                self.error_offset = Vec3::ZERO;
                self.last_error_time = cg_time;
            }
            self.last_vehicle_ent = Some(binding.vehicle_entity_num);
            self.last_predicted_origin = state.origin;
        } else {
            self.last_vehicle_ent = Some(binding.vehicle_entity_num);
            self.error_offset = Vec3::ZERO;
            // Responsive local aim preview for Tank Top MG gunner.
            if seat.role == SeatRole::Gunner
                && let Some(last_cmd) = unacked_cmds.last()
            {
                state.top_mg_pitch = short2angle(last_cmd.angles[0] as i16)
                    .clamp(seat.pitch_min_deg, seat.pitch_max_deg);
                state.top_mg_yaw = short2angle(last_cmd.angles[1] as i16);
            }
        }

        Some(state)
    }

    /// Current smoothed reconciliation offset (Z-up Quake units) applied only to camera/visuals.
    #[must_use]
    pub const fn smoothed_error_offset(&self) -> Vec3 {
        self.error_offset
    }
}

/// Compute the Z-up camera pose for a player seated in `vehicle` at `seat_index`.
#[must_use]
pub fn compute_vehicle_camera(
    vehicle: &VehicleMoveState,
    seat_index: u8,
    player_aim_deg: Vec3,
    mode: VehicleCameraMode,
    world: Option<&dyn CollisionWorld>,
    vehicle_entity_num: i32,
) -> Option<VehicleCameraPose> {
    let spec = vehicle_spec(vehicle.vehicle_type);
    let seat = spec.seats.get(usize::from(seat_index))?;
    let pose = vehicle_seat_world_transform(vehicle, seat_index)?;

    let aim_angles = match seat.role {
        SeatRole::DriverGunner => Vec3::new(vehicle.turret_pitch, vehicle.turret_yaw, 0.0),
        SeatRole::Gunner => Vec3::new(vehicle.top_mg_pitch, vehicle.top_mg_yaw, 0.0),
        SeatRole::Driver | SeatRole::Passenger => Vec3::new(
            player_aim_deg
                .x
                .clamp(seat.pitch_min_deg, seat.pitch_max_deg),
            player_aim_deg.y,
            0.0,
        ),
    };

    match mode {
        VehicleCameraMode::FirstPerson => Some(VehicleCameraPose {
            origin: pose.eye_origin,
            angles_deg: aim_angles,
            mode,
        }),
        VehicleCameraMode::ThirdPerson => {
            let (fwd, _, _) = angle_vectors(aim_angles);
            let pivot = vehicle.origin + Vec3::new(0.0, 0.0, CHASE_CAM_UP_OFFSET);
            let desired = pivot - fwd * CHASE_CAM_BACK_DIST;
            let origin = if let Some(w) = world {
                let tr = w.trace_world_and_entities(
                    pivot,
                    desired,
                    Vec3::splat(-6.0),
                    Vec3::splat(6.0),
                    vehicle_entity_num,
                    MASK_SOLID,
                    false,
                );
                if tr.fraction < 1.0 && !tr.all_solid {
                    pivot.lerp(desired, (tr.fraction * 0.92).clamp(0.1, 1.0))
                } else {
                    desired
                }
            } else {
                desired
            };
            Some(VehicleCameraPose {
                origin,
                angles_deg: aim_angles,
                mode,
            })
        }
    }
}

/// Resolve a remote seated player's Z-up world [`SeatWorldPose`] from their parent vehicle entity
/// inside `entities`, avoiding passenger jitter or drift relative to moving hulls.
#[must_use]
pub fn resolve_seated_entity_pose(
    player_es: &EntityState,
    entities: &[EntityState],
) -> Option<SeatWorldPose> {
    let binding = decode_entity_vehicle_seat(player_es)?;
    let net = entities
        .iter()
        .find(|e| e.number == binding.vehicle_entity_num)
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
    let net = entities
        .iter()
        .find(|e| e.number == binding.vehicle_entity_num)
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

    Some(VehicleHudState {
        vehicle_entity_num: net.entity_num,
        vehicle_type,
        display_name: spec.display_name,
        local_seat_index: binding.seat_index,
        local_seat_role: local_seat.role,
        health,
        max_health,
        health_fraction,
        speed_kmh: net.forward_speed * QUAKE_UNITS_PER_SEC_TO_KMH,
        has_main_cannon: spec.main_cannon_damage > 0,
        cannon_ready: net.cannon_reload_byte == u8::MAX,
        cannon_reload_fraction: f32::from(net.cannon_reload_byte) / 255.0,
        has_top_mg: spec.top_mg_damage > 0,
        top_mg_heat_fraction: f32::from(net.top_mg_heat) / 255.0,
        top_mg_overheated: net.mg_overheated,
        destroyed: net.destroyed,
        respawn_remaining_secs,
        can_fire_personal_weapon: local_seat.can_fire_personal_weapon,
        seats,
    })
}

#[cfg(test)]
mod tests {
    use etgold_net::{
        PlayerVehicleSeat, WIRE_MAX_VEHICLE_SEATS, encode_entity_vehicle_seat,
        encode_player_vehicle_seat,
    };
    use etgold_physics::IbspCollisionWorld;

    use super::*;

    #[test]
    fn vehicle_hud_camera_and_seated_pose_work_for_tank_and_truck() {
        let mut occ = [None; WIRE_MAX_VEHICLE_SEATS];
        occ[0] = Some(0);
        occ[1] = Some(4);
        let tank_net = VehicleNetState {
            entity_num: 512,
            vehicle_type_id: VehicleType::Tank.to_wire_u8(),
            team_num: 1,
            origin: Vec3::new(-9000.0, 0.0, 24.0),
            hull_angles: Vec3::new(0.0, 45.0, 0.0),
            turret_yaw: 90.0,
            turret_pitch: -8.0,
            top_mg_yaw: 135.0,
            top_mg_pitch: -15.0,
            health: 450,
            max_health: 600,
            forward_speed: 160.0,
            seat_count: 2,
            occupants: occ,
            cannon_reload_byte: 128,
            top_mg_heat: 64,
            ..Default::default()
        };
        let tank_es = tank_net.to_entity_state(1000, 0);

        let mut ps = PlayerState::default();
        encode_player_vehicle_seat(
            &mut ps,
            Some(PlayerVehicleSeat {
                vehicle_entity_num: 512,
                seat_index: 1,
            }),
        );
        let hud = build_vehicle_hud(&ps, &[tank_es], 1000).expect("tank hud");
        assert_eq!(hud.display_name, "Battle Tank");
        assert_eq!(hud.local_seat_role, SeatRole::Gunner);
        assert_eq!(hud.seats.len(), 2);
        assert!(hud.seats[0].occupied);
        assert!(hud.seats[1].is_local_player);
        assert!(hud.has_main_cannon && !hud.cannon_ready);
        assert!(hud.has_top_mg && hud.top_mg_heat_fraction > 0.2);

        // Remote top gunner entity derives its world seat pose cleanly from the tank.
        let mut remote_es = EntityState {
            number: 4,
            e_type: 1,
            ..Default::default()
        };
        encode_entity_vehicle_seat(
            &mut remote_es,
            Some(PlayerVehicleSeat {
                vehicle_entity_num: 512,
                seat_index: 1,
            }),
        );
        let pose = resolve_seated_entity_pose(&remote_es, &[tank_es]).expect("seat pose");
        assert!(pose.origin.z > tank_net.origin.z + 60.0);

        // Both first-person and third-person cameras return finite Z-up poses.
        let world = IbspCollisionWorld::empty();
        let mv = net_state_to_vehicle_move(&tank_net, 1000).expect("move state");
        let fp = compute_vehicle_camera(
            &mv,
            1,
            Vec3::ZERO,
            VehicleCameraMode::FirstPerson,
            Some(&world),
            512,
        )
        .expect("fp cam");
        let tp = compute_vehicle_camera(
            &mv,
            0,
            Vec3::ZERO,
            VehicleCameraMode::ThirdPerson,
            Some(&world),
            512,
        )
        .expect("tp cam");
        assert!(fp.origin.is_finite() && tp.origin.is_finite());
        assert!(tp.origin.distance(mv.origin) > 100.0);
    }
}
