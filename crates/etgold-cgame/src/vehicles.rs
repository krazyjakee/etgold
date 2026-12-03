//! Client-side (`etgold-cgame`) drivable vehicle prediction, seat-parented entity pose resolution,
//! camera calculation, and pure-Rust vehicle HUD view-model (issue #58 / plan §7b.3).
//!
//! Strictly pure Rust (Bevy-free) in native id Tech 3 **Z-up `f32`** Quake units.

use etgold_net::{
    EntityState, PlayerState, UserCmd, VehicleNetState, decode_entity_vehicle_seat,
    decode_player_vehicle_seat, short2angle,
};
use etgold_physics::{
    ClipMap, CollisionWorld, MASK_SOLID, SeatRole, SeatWorldPose, VehicleMoveInput,
    VehicleMoveState, VehicleType, VmoveConfig, angle_vectors, shortest_deg_delta,
    vehicle_seat_world_transform, vehicle_spec, vmove,
};
use glam::Vec3;

use crate::interp::InterpolatedEntity;

/// Conversion factor from id Tech 3 units/sec to km/h (`32 id units ≈ 1 meter`, `1 m/s = 3.6 km/h`).
const QUAKE_UNITS_PER_SEC_TO_KMH: f32 = 3.6 / 32.0;

/// Distance (Quake units) behind the vehicle in third-person chase camera mode.
const CHASE_CAM_BACK_DIST: f32 = 310.0;

/// Vertical elevation offset (Quake units) above the vehicle origin in third-person chase mode,
/// clearing the original Churchill turret roof and top-mounted MG nest.
const CHASE_CAM_UP_OFFSET: f32 = 142.0;

/// Minimum reconciliation mismatch (Quake units) before snapping/smoothing driver prediction error.
const VEHICLE_PREDICT_SNAP_DIST: f32 = 192.0;

/// Window (ms) over which a driver reconciliation error is blended out (`cg_errorDecay`).
pub const VEHICLE_ERROR_DECAY_MS: i32 = 100;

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
        grounded: false,
        ground_normal: Vec3::Z,
        destroyed: net.destroyed,
    })
}

/// The vehicle seat the local player occupies this frame, with the vehicle state the camera,
/// the local seat pose and the vehicle renderer share (driver: `bg_vmove`-predicted;
/// other seats: the interpolated snapshot vehicle).
#[derive(Debug, Clone, PartialEq)]
pub struct LocalSeatedVehicle {
    /// Networked vehicle entity number.
    pub vehicle_entity_num: i32,
    /// Zero-based seat index.
    pub seat_index: u8,
    /// Functional role of the seat.
    pub role: SeatRole,
    /// Vehicle state at the current client time.
    pub state: VehicleMoveState,
    /// `true` when [`Self::state`] came from local `bg_vmove` prediction.
    pub predicted: bool,
}

impl LocalSeatedVehicle {
    /// World pose of the local player's seat.
    #[must_use]
    pub fn seat_pose(&self) -> Option<SeatWorldPose> {
        vehicle_seat_world_transform(&self.state, self.seat_index)
    }
}

/// Vehicle state of an interpolated `ET_VEHICLE` entity: hull origin / angles come from the
/// interpolated trajectory, articulation (turret, MG, wheels) from the latest snapshot.
#[must_use]
pub fn interpolated_vehicle_move(ent: &InterpolatedEntity) -> Option<VehicleMoveState> {
    let mut net = VehicleNetState::from_entity_state(&ent.state)?;
    if ent.origin.is_finite() {
        net.origin = ent.origin;
    }
    if ent.angles.is_finite() {
        net.hull_angles = ent.angles;
    }
    net_state_to_vehicle_move(&net, 0)
}

/// Client-side vehicle predictor that replays unacknowledged driver `UserCmd`s through
/// [`etgold_physics::vmove`] against the client's [`CollisionWorld`].
#[derive(Debug, Clone, Default)]
pub struct ClientVehiclePredictor {
    last_vehicle_ent: Option<i32>,
    last_predicted_origin: Vec3,
    error_offset: Vec3,
    last_error_time: i32,
    /// `(command_time, predicted hull origin)` of recent prediction passes, compared with the
    /// server's hull once it acknowledges that command.
    history: std::collections::VecDeque<(i32, Vec3)>,
    /// Distance between the server-acknowledged hull origin and what was predicted for the
    /// same command (`0` until measured). Logged at `etgold_cgame::vehpred=debug`.
    pub last_reconcile_error: f32,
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
        self.history.clear();
        self.last_reconcile_error = 0.0;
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
            if let Some(&(_, predicted)) = self
                .history
                .iter()
                .find(|(time, _)| *time == ps.command_time)
            {
                // The server disagreed with what we predicted for this command (e.g. a
                // rate-limited command it skipped): hide the jump with `cg_errorDecay`-style
                // smoothing, snapping only on gross mispredictions.
                let delta = predicted - state.origin;
                self.last_reconcile_error = delta.length();
                if self.last_reconcile_error >= VEHICLE_PREDICT_SNAP_DIST {
                    self.error_offset = Vec3::ZERO;
                } else if self.last_reconcile_error > 0.01 {
                    self.error_offset = self.smoothed_error_offset(cg_time) + delta;
                    self.last_error_time = cg_time;
                }
                tracing::debug!(
                    target: "etgold_cgame::vehpred",
                    command_time = ps.command_time,
                    error = self.last_reconcile_error,
                    "vehicle prediction reconciled"
                );
            }
            self.history.retain(|(time, _)| *time > ps.command_time);
            for cmd in unacked_cmds {
                if cmd.server_time <= state.command_time {
                    continue;
                }
                let aim = Vec3::new(
                    short2angle((cmd.angles[0].wrapping_add(ps.delta_angles[0])) as i16),
                    short2angle((cmd.angles[1].wrapping_add(ps.delta_angles[1])) as i16),
                    short2angle((cmd.angles[2].wrapping_add(ps.delta_angles[2])) as i16),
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
                if self
                    .history
                    .back()
                    .is_none_or(|(t, _)| *t < state.command_time)
                {
                    if self.history.len() >= 256 {
                        self.history.pop_front();
                    }
                    self.history.push_back((state.command_time, state.origin));
                }
            }

            if self.last_vehicle_ent != Some(binding.vehicle_entity_num) {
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
                state.top_mg_pitch =
                    short2angle((last_cmd.angles[0].wrapping_add(ps.delta_angles[0])) as i16)
                        .clamp(seat.pitch_min_deg, seat.pitch_max_deg);
                state.top_mg_yaw =
                    short2angle((last_cmd.angles[1].wrapping_add(ps.delta_angles[1])) as i16);
            }
        }

        Some(state)
    }

    /// Resolve the local player's seated vehicle for this frame (`None` when on foot).
    ///
    /// Drivers replay `unacked_cmds` through [`vmove`] against the client's ETGold World
    /// collision (the exact model the Native server steps); gunners and passengers ride the
    /// interpolated vehicle so their view and the rendered hull never drift apart.
    pub fn resolve_local_seat(
        &mut self,
        ps: &PlayerState,
        snapshot_entities: &[EntityState],
        rendered_entities: &[InterpolatedEntity],
        unacked_cmds: &[UserCmd],
        clipmap: &ClipMap,
        cg_time: i32,
    ) -> Option<LocalSeatedVehicle> {
        let Some(binding) = decode_player_vehicle_seat(ps) else {
            self.reset();
            return None;
        };
        let interpolated = rendered_entities
            .iter()
            .find(|e| e.number == binding.vehicle_entity_num)
            .and_then(interpolated_vehicle_move);
        let snapshot = snapshot_entities
            .iter()
            .find(|e| e.number == binding.vehicle_entity_num)
            .and_then(VehicleNetState::from_entity_state)
            .and_then(|net| net_state_to_vehicle_move(&net, ps.command_time));
        let vehicle_type = interpolated
            .as_ref()
            .or(snapshot.as_ref())
            .map(|s| s.vehicle_type)?;
        let role = vehicle_spec(vehicle_type)
            .seats
            .get(usize::from(binding.seat_index))?
            .role;

        if self.last_vehicle_ent != Some(binding.vehicle_entity_num) {
            tracing::info!(
                target: "etgold_cgame::vehpred",
                vehicle = binding.vehicle_entity_num,
                seat = binding.seat_index,
                ?role,
                vmove_prediction = role.is_driver() && clipmap.egw_world().is_some(),
                "local player seated in vehicle"
            );
        }
        if role.is_driver()
            && let Some(world) = clipmap.egw_world()
            && let Some(mut state) = self.predict_local_vehicle(
                ps,
                snapshot_entities,
                unacked_cmds,
                world,
                &VmoveConfig::default(),
                cg_time,
            )
        {
            state.origin += self.smoothed_error_offset(cg_time);
            return Some(LocalSeatedVehicle {
                vehicle_entity_num: binding.vehicle_entity_num,
                seat_index: binding.seat_index,
                role,
                state,
                predicted: true,
            });
        }
        self.last_vehicle_ent = Some(binding.vehicle_entity_num);
        let mut state = interpolated.or(snapshot)?;
        // Responsive local aim preview for the Tank top-MG gunner.
        if role == SeatRole::Gunner
            && let Some(last_cmd) = unacked_cmds.last()
            && let Some(seat) = vehicle_spec(vehicle_type)
                .seats
                .get(usize::from(binding.seat_index))
        {
            state.top_mg_pitch =
                short2angle((last_cmd.angles[0].wrapping_add(ps.delta_angles[0])) as i16)
                    .clamp(seat.pitch_min_deg, seat.pitch_max_deg);
            state.top_mg_yaw =
                short2angle((last_cmd.angles[1].wrapping_add(ps.delta_angles[1])) as i16);
        }
        Some(LocalSeatedVehicle {
            vehicle_entity_num: binding.vehicle_entity_num,
            seat_index: binding.seat_index,
            role,
            state,
            predicted: false,
        })
    }

    /// Remaining reconciliation offset (Z-up Quake units) at `cg_time`, decaying linearly to
    /// zero over [`VEHICLE_ERROR_DECAY_MS`]; applied only to the camera and visuals.
    #[must_use]
    pub fn smoothed_error_offset(&self, cg_time: i32) -> Vec3 {
        let elapsed = (cg_time - self.last_error_time).max(0) as f32;
        let f = 1.0 - elapsed / VEHICLE_ERROR_DECAY_MS as f32;
        if f > 0.0 {
            self.error_offset * f
        } else {
            Vec3::ZERO
        }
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

/// Camera for the local seated player: the seat's eye (first person) or a chase camera behind
/// the hull (third person), looking along the player's own view angles. The chase camera is
/// pulled in front of world geometry with a box trace against `clipmap`.
#[must_use]
pub fn local_vehicle_view(
    seated: &LocalSeatedVehicle,
    view_angles_deg: Vec3,
    mode: VehicleCameraMode,
    clipmap: &ClipMap,
) -> Option<VehicleCameraPose> {
    let seat = vehicle_spec(seated.state.vehicle_type)
        .seats
        .get(usize::from(seated.seat_index))?;
    let pose = seated.seat_pose()?;
    let mut angles = view_angles_deg;
    let (pitch_min, pitch_max) = match mode {
        VehicleCameraMode::FirstPerson => (seat.pitch_min_deg, seat.pitch_max_deg),
        // Chase camera allows looking further down into the Tank Arena bowl from ridges.
        VehicleCameraMode::ThirdPerson => {
            (seat.pitch_min_deg.min(-25.0), seat.pitch_max_deg.max(24.0))
        }
    };
    angles.x = angles.x.clamp(pitch_min, pitch_max);
    angles.z = 0.0;
    let origin = match mode {
        VehicleCameraMode::FirstPerson => pose.eye_origin,
        VehicleCameraMode::ThirdPerson => {
            // Keep the chase arm from diving into the ground behind the hull when aiming upward.
            let orbit_pitch = angles.x.clamp(-14.0, 24.0);
            let (fwd, _, _) = angle_vectors(Vec3::new(orbit_pitch, angles.y, 0.0));
            let pivot = seated.state.origin + Vec3::new(0.0, 0.0, CHASE_CAM_UP_OFFSET);
            let desired = pivot - fwd * CHASE_CAM_BACK_DIST;
            let tr = clipmap.box_trace(
                pivot,
                desired,
                Vec3::splat(-6.0),
                Vec3::splat(6.0),
                0,
                MASK_SOLID,
            );
            if tr.start_solid || tr.all_solid {
                pivot
            } else {
                pivot.lerp(desired, tr.fraction.clamp(0.0, 1.0))
            }
        }
    };
    origin.is_finite().then_some(VehicleCameraPose {
        origin,
        angles_deg: angles,
        mode,
    })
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
    let vehicle = rendered
        .iter()
        .find(|e| e.number == binding.vehicle_entity_num)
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

#[cfg(test)]
mod tests {
    use etgold_net::{
        PlayerVehicleSeat, WIRE_MAX_VEHICLE_SEATS, encode_entity_vehicle_seat,
        encode_player_vehicle_seat,
    };
    use etgold_physics::IbspCollisionWorld;

    use super::*;

    /// Flat ETGold World (`z = 0`) over `[-4096, 4096]^2` wrapped in an EGW-backed clip map.
    fn flat_egw_clip() -> ClipMap {
        use etgold_bsp::{
            EGW_FORMAT_VERSION, EgwHeightfieldTile, EgwHeightfieldTileData, EgwManifest,
            EgwSunLight,
        };
        let res = 9_u32;
        let tile = EgwHeightfieldTile {
            origin_xy: [-4096.0, -4096.0],
            tile_size: 8192.0,
            resolution: res,
            min_z: 0.0,
            max_z: 256.0,
            height_path: "maps/flat/tile_0.ehf".to_owned(),
            splat_path: None,
            surface_flags: 0,
            material_layers: Vec::new(),
        };
        let data = EgwHeightfieldTileData {
            width: res,
            height: res,
            min_z: 0.0,
            max_z: 256.0,
            samples: vec![0; (res * res) as usize],
        };
        let manifest = EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "flat".to_owned(),
            world_mins: [-4096.0, -4096.0, -512.0],
            world_maxs: [4096.0, 4096.0, 2048.0],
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
        let world = etgold_physics::EgwCollisionWorld::from_manifest(
            &manifest,
            vec![etgold_physics::EgwHeightfieldData::new(tile, data)],
        );
        ClipMap::from_egw(std::sync::Arc::new(world))
    }

    fn tank_net(
        state: &VehicleMoveState,
        occupants: [Option<u8>; WIRE_MAX_VEHICLE_SEATS],
    ) -> VehicleNetState {
        VehicleNetState {
            entity_num: 512,
            vehicle_type_id: VehicleType::Tank.to_wire_u8(),
            team_num: 1,
            origin: state.origin,
            velocity: state.velocity,
            hull_angles: state.hull_angles,
            turret_yaw: state.turret_yaw,
            turret_pitch: state.turret_pitch,
            top_mg_yaw: state.top_mg_yaw,
            top_mg_pitch: state.top_mg_pitch,
            wheel_spin_deg: state.wheel_spin_deg,
            steer_angle_deg: state.steer_angle_deg,
            health: 600,
            max_health: 600,
            seat_count: 2,
            occupants,
            ..Default::default()
        }
    }

    fn seated_ps(command_time: i32, seat_index: u8) -> PlayerState {
        let mut ps = PlayerState {
            command_time,
            ..Default::default()
        };
        encode_player_vehicle_seat(
            &mut ps,
            Some(PlayerVehicleSeat {
                vehicle_entity_num: 512,
                seat_index,
            }),
        );
        ps
    }

    fn interp(state: EntityState) -> InterpolatedEntity {
        InterpolatedEntity {
            number: state.number,
            e_type: state.e_type,
            e_flags: state.e_flags,
            origin: state.pos.tr_base,
            angles: state.apos.tr_base,
            velocity: state.pos.tr_delta,
            inline_model_index: None,
            model_index: state.modelindex,
            weapon: state.weapon,
            client_num: state.client_num,
            team_num: state.team_num,
            teleported: false,
            state,
        }
    }

    #[test]
    fn driver_prediction_replays_server_vmove_exactly_across_acks() {
        let clip = flat_egw_clip();
        let world = clip.egw_world().expect("egw world");
        let cfg = VmoveConfig::default();
        let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
        occupants[0] = Some(0);
        let start =
            VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(0.0, 0.0, 24.0), 0.0, 1000);
        let cmds: Vec<UserCmd> = (1..=150)
            .map(|i| UserCmd {
                server_time: 1000 + i * 8,
                forward_move: 127,
                right_move: if i > 75 { 64 } else { 0 },
                ..Default::default()
            })
            .collect();
        let server_step = |state: &mut VehicleMoveState, cmd: &UserCmd| {
            let input = VehicleMoveInput {
                server_time: cmd.server_time,
                forward_move: cmd.forward_move,
                right_move: cmd.right_move,
                up_move: cmd.up_move,
                driver_aim_angles: Vec3::ZERO,
                has_driver: true,
                top_gunner_aim_angles: None,
            };
            vmove(state, &input, world, 512, &cfg);
        };
        let mut server = start.clone();
        let mut acked = start.clone();
        for (i, cmd) in cmds.iter().enumerate() {
            server_step(&mut server, cmd);
            if i < 75 {
                server_step(&mut acked, cmd);
            }
        }
        assert!(server.origin.x > 20.0, "the tank drove forward");
        assert!(server.hull_angles.y != 0.0, "and turned");

        let mut predictor = ClientVehiclePredictor::new();
        // Snapshot before any command was acknowledged: replay all 150 commands.
        let es0 = tank_net(&start, occupants).to_entity_state(1000, 0);
        let seated = predictor
            .resolve_local_seat(&seated_ps(1000, 0), &[es0], &[], &cmds, &clip, 1320)
            .expect("seated");
        assert!(seated.predicted);
        assert_eq!(seated.role, SeatRole::DriverGunner);
        assert_eq!(seated.state.origin, server.origin);
        assert_eq!(seated.state.hull_angles, server.hull_angles);

        // The server acknowledges command 75: the new base replays the rest to the same state
        // and the reconciliation error against the earlier prediction is exactly zero.
        let ack_time = cmds[74].server_time;
        let es1 = tank_net(&acked, occupants).to_entity_state(ack_time, 0);
        let seated = predictor
            .resolve_local_seat(&seated_ps(ack_time, 0), &[es1], &[], &cmds, &clip, 1330)
            .expect("seated");
        assert_eq!(seated.state.origin, server.origin);
        assert_eq!(predictor.last_reconcile_error, 0.0);

        // Seat cameras: first person at the seat eye, chase camera ~260 units behind the hull.
        let fp = local_vehicle_view(&seated, Vec3::ZERO, VehicleCameraMode::FirstPerson, &clip)
            .expect("fp");
        assert_eq!(fp.origin, seated.seat_pose().expect("pose").eye_origin);
        let tp = local_vehicle_view(&seated, Vec3::ZERO, VehicleCameraMode::ThirdPerson, &clip)
            .expect("tp");
        let back = seated.state.origin + Vec3::new(0.0, 0.0, CHASE_CAM_UP_OFFSET) - tp.origin;
        assert!((back.length() - CHASE_CAM_BACK_DIST).abs() < 1.0);

        // Leaving the vehicle drops the seat.
        assert!(
            predictor
                .resolve_local_seat(&PlayerState::default(), &[], &[], &cmds, &clip, 1340)
                .is_none()
        );
    }

    #[test]
    fn remote_crew_ride_the_interpolated_hull_and_hidden_seats_are_not_drawn() {
        let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
        occupants[0] = Some(3);
        occupants[1] = Some(4);
        let state =
            VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(100.0, 0.0, 10.0), 90.0, 0);
        let tank = interp(tank_net(&state, occupants).to_entity_state(0, 0));
        let crew = |client: i32, seat_index: u8| {
            let mut es = EntityState {
                number: client,
                e_type: 1,
                ..Default::default()
            };
            encode_entity_vehicle_seat(
                &mut es,
                Some(PlayerVehicleSeat {
                    vehicle_entity_num: 512,
                    seat_index,
                }),
            );
            interp(es)
        };
        let rendered = [tank.clone(), crew(3, 0), crew(4, 1)];
        // Tank driver sits inside the armoured hull.
        assert_eq!(seated_crew_pose(&rendered[1], &rendered), Some(None));
        // The exposed top gunner rides on the turret roof.
        let pose = seated_crew_pose(&rendered[2], &rendered)
            .flatten()
            .expect("gunner pose");
        assert!(pose.origin.z > state.origin.z + 60.0);
        // On-foot players are untouched.
        let walker = interp(EntityState {
            number: 5,
            e_type: 1,
            ..Default::default()
        });
        assert_eq!(seated_crew_pose(&walker, &rendered), None);
    }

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
