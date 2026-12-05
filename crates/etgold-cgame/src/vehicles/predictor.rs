use std::sync::Arc;

use etgold_net::{
    CMD_BACKUP, EntityState, PlayerState, UserCmd, VehicleNetState, angle2short,
    decode_entity_vehicle_def_id, decode_player_vehicle_seat, short2angle,
};
use etgold_physics::{
    CONTENTS_BODY, ClipMap, CollisionWorld, CompositeWorld, DynamicEntityCollider,
    DynamicVehicleSpec, MASK_PLAYERSOLID, SeatRole, SeatWorldPose, VehicleDefId,
    VehicleDefRegistry, VehicleMoveInput, VehicleMoveState, VehicleType, VmoveConfig,
    normalize_deg_360, shortest_deg_delta, vehicle_seat_world_transform_with_spec, vmove_with_spec,
};
use glam::Vec3;

use super::camera::{
    CHASE_ARM_CACHE_FRAME_PIVOT_EPS_SQ, CHASE_ARM_IN_SEC, CHASE_ARM_OUT_SEC,
    CHASE_CAM_SUSPENSION_FOLLOW, CHASE_CAM_UP_OFFSET, CHASE_PIVOT_SMOOTH_SEC,
    CHASE_PIVOT_SNAP_DIST, CachedChaseArmTrace, VehicleCameraMode, VehiclePresentation,
    chase_arm_direction, chase_arm_fraction, clamp_seat_view_angles,
};
use super::motion::{
    SuspensionOffset, VehiclePoseSmoother, VehicleSuspensionFx, exp_blend, smooth_damp,
    suspension_tuning_for_spec,
};
use super::{builtin_vehicle_registry, decode_vehicle_def_id, fallback_vehicle_type_for_spec};
use crate::interp::{InterpolatedEntity, find_entity_by_num, find_interpolated_by_num};

/// Ground contact reach (Quake units) used to seed `grounded` before replaying driver commands,
/// so a hull resting on the ground starts grounded (as the server carries it).
const SEED_GROUND_REACH: f32 = 4.0;

/// Minimum reconciliation mismatch (Quake units) before snapping/smoothing driver prediction error.
const VEHICLE_PREDICT_SNAP_DIST: f32 = 192.0;

/// Window (ms) over which a driver reconciliation error is eased out (`cg_errorDecay`). The
/// decay follows a smoothstep so the correction starts and ends without a velocity kink.
pub const VEHICLE_ERROR_DECAY_MS: i32 = 150;

/// Convert a decoded [`VehicleNetState`] into a [`VehicleMoveState`] suitable for `bg_vmove`
/// prediction or seat-transform evaluation (built-in Tank / Transport Truck archetypes only;
/// see [`net_state_to_vehicle_move_with_registry`] for data-driven custom definitions).
///
/// Ground contact is not on the wire: `grounded` starts `false` here and driver prediction
/// re-seeds it from the collision world before replaying commands (see
/// [`ClientVehiclePredictor::resolve_local_seat`]).
#[must_use]
pub fn net_state_to_vehicle_move(
    net: &VehicleNetState,
    command_time: i32,
) -> Option<VehicleMoveState> {
    let vehicle_type = VehicleType::from_wire_u8(net.vehicle_type_id)?;
    Some(net_state_to_vehicle_move_inner(
        net,
        vehicle_type,
        command_time,
    ))
}

/// Convert a decoded [`VehicleNetState`] into a [`VehicleMoveState`] using an explicit
/// [`DynamicVehicleSpec`].
#[must_use]
pub fn net_state_to_vehicle_move_with_spec(
    net: &VehicleNetState,
    spec: &DynamicVehicleSpec,
    command_time: i32,
) -> VehicleMoveState {
    net_state_to_vehicle_move_inner(net, fallback_vehicle_type_for_spec(spec), command_time)
}

/// Resolve `net.vehicle_type_id` against `registry` and construct its [`VehicleMoveState`].
#[must_use]
pub fn net_state_to_vehicle_move_with_registry(
    net: &VehicleNetState,
    registry: &VehicleDefRegistry,
    command_time: i32,
) -> Option<(VehicleDefId, VehicleMoveState)> {
    let def_id = decode_vehicle_def_id(net)?;
    let spec = registry.get_spec(def_id)?;
    Some((
        def_id,
        net_state_to_vehicle_move_with_spec(net, spec, command_time),
    ))
}

fn net_state_to_vehicle_move_inner(
    net: &VehicleNetState,
    vehicle_type: VehicleType,
    command_time: i32,
) -> VehicleMoveState {
    VehicleMoveState {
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
    }
}

/// The vehicle seat the local player occupies this frame, with the vehicle state the camera,
/// the local seat pose and the vehicle renderer share (driver: `bg_vmove`-predicted;
/// other seats: the interpolated snapshot vehicle).
#[derive(Debug, Clone, PartialEq)]
pub struct LocalSeatedVehicle {
    /// Networked vehicle entity number.
    pub vehicle_entity_num: i32,
    /// Data-driven vehicle definition ID (`0 = tank`, `1 = transport_truck`, `2+ = custom`).
    pub def_id: VehicleDefId,
    /// Runtime physics/seat specification backing this vehicle.
    pub spec: Arc<DynamicVehicleSpec>,
    /// Zero-based seat index.
    pub seat_index: u8,
    /// Functional role of the seat.
    pub role: SeatRole,
    /// Vehicle state at the current client time.
    pub state: VehicleMoveState,
    /// `true` when [`Self::state`] came from local `bg_vmove` prediction.
    pub predicted: bool,
    /// Presentation pose shared by the camera and the hull renderer (never fed back into
    /// prediction).
    pub presentation: VehiclePresentation,
}

/// `true` when seat `seat_index` of `spec` has something to aim (so a crosshair is useful),
/// mirroring the server's seated fire routing: a driver-gunner's main cannon, a gunner's mounted
/// MG, or a passenger seat with `can_fire_personal_weapon`. Pure drivers never fire.
#[must_use]
pub fn seat_can_aim(spec: &DynamicVehicleSpec, seat_index: u8) -> bool {
    let Some(seat) = spec.seats.get(usize::from(seat_index)) else {
        return false;
    };
    let mounted = seat.weapon_slot.is_some();
    match seat.role {
        SeatRole::Driver => false,
        SeatRole::DriverGunner => mounted || spec.main_cannon_damage > 0,
        SeatRole::Gunner => mounted || spec.top_mg_damage > 0,
        SeatRole::Passenger => seat.can_fire_personal_weapon,
    }
}

impl LocalSeatedVehicle {
    /// World pose of the local player's seat.
    #[must_use]
    pub fn seat_pose(&self) -> Option<SeatWorldPose> {
        vehicle_seat_world_transform_with_spec(&self.state, &self.spec, self.seat_index)
    }

    /// `true` when the local seat has something to aim; see [`seat_can_aim`].
    #[must_use]
    pub fn seat_can_aim(&self) -> bool {
        seat_can_aim(&self.spec, self.seat_index)
    }

    /// `true` when this seat may use the third-person chase camera in normal gameplay (tracked
    /// armoured vehicle drivers such as tanks; wheeled cars/trucks and non-driver seats stay in
    /// first person).
    #[must_use]
    pub fn allows_chase_camera(&self) -> bool {
        self.role.is_driver() && self.spec.allows_driver_chase_camera()
    }

    /// Effective camera mode for the local seated player given `cg_thirdPerson != 0` and the
    /// driver's `weapalt` first-person optic toggle (`driver_first_person`).
    #[must_use]
    pub fn camera_mode(
        &self,
        third_person_cvar: bool,
        driver_first_person: bool,
    ) -> VehicleCameraMode {
        let chase = if self.allows_chase_camera() {
            third_person_cvar || !driver_first_person
        } else {
            third_person_cvar
        };
        if chase {
            VehicleCameraMode::ThirdPerson
        } else {
            VehicleCameraMode::FirstPerson
        }
    }

    /// Unsprung chassis pose and sprung-body offset to draw at render time `time_ms + sub_ms`.
    #[must_use]
    pub fn presentation_at(
        &self,
        time_ms: i32,
        sub_ms: f32,
    ) -> (VehicleMoveState, SuspensionOffset) {
        self.presentation.sample(time_ms, sub_ms)
    }

    /// Rendered (sprung-body) hull state at render time `time_ms + sub_ms`.
    #[must_use]
    pub fn visual_state(&self, time_ms: i32, sub_ms: f32) -> VehicleMoveState {
        let (chassis, suspension) = self.presentation_at(time_ms, sub_ms);
        suspension.apply_for_spec(&chassis, &self.spec)
    }
}

/// Vehicle state of an interpolated `ET_VEHICLE` entity (built-in Tank / Transport Truck
/// archetypes only; see [`interpolated_vehicle_move_with_registry`] for data-driven definitions).
#[must_use]
pub fn interpolated_vehicle_move(ent: &InterpolatedEntity) -> Option<VehicleMoveState> {
    interpolated_vehicle_move_with_registry(ent, builtin_vehicle_registry()).map(|(_, mv)| mv)
}

/// Vehicle definition ID and state of an interpolated `ET_VEHICLE` entity resolved against
/// `registry`: hull origin / angles come from the interpolated trajectory, articulation (turret,
/// MG, wheels) from the latest snapshot.
#[must_use]
pub fn interpolated_vehicle_move_with_registry(
    ent: &InterpolatedEntity,
    registry: &VehicleDefRegistry,
) -> Option<(VehicleDefId, VehicleMoveState)> {
    let def_id = VehicleDefId(decode_entity_vehicle_def_id(&ent.state)?);
    let spec = registry.get_spec(def_id)?;
    let mut net = VehicleNetState::from_entity_state(&ent.state)?;
    if ent.origin.is_finite() {
        net.origin = ent.origin;
    }
    if ent.angles.is_finite() {
        net.hull_angles = ent.angles;
    }
    Some((def_id, net_state_to_vehicle_move_with_spec(&net, spec, 0)))
}

/// Key identifying the authoritative snapshot base, definition, seat, config, and collision world
/// backing [`ClientVehiclePredictor`]'s cached `vmove` replay chain.
#[derive(Debug, Clone, PartialEq)]
struct VehicleReplayBaseKey {
    snap_server_time: Option<i32>,
    vehicle_entity_num: i32,
    def_id: VehicleDefId,
    registry_ptr: usize,
    seat_index: u8,
    base_state: VehicleMoveState,
    has_top_gunner: bool,
    delta_angles: [i32; 3],
    cfg: VmoveConfig,
    world_ptr: usize,
}

/// One cached `vmove` replay step inside [`VehicleReplayRing`].
#[derive(Debug, Clone)]
struct VehicleReplayStep {
    input: VehicleMoveInput,
    state: VehicleMoveState,
    /// Rebased `delta_angles[1]` after this step's hull yaw update (for yaw-limited seats).
    delta_yaw: i32,
}

/// Fixed-size backup ring (`CMD_BACKUP` slots) of cached `vmove` steps.
#[derive(Debug, Clone)]
struct VehicleReplayRing {
    slots: Box<[Option<VehicleReplayStep>; CMD_BACKUP]>,
}

impl Default for VehicleReplayRing {
    fn default() -> Self {
        Self {
            slots: Box::new([const { None }; CMD_BACKUP]),
        }
    }
}

/// Client-side vehicle predictor that replays unacknowledged driver `UserCmd`s through
/// [`etgold_physics::vmove_with_spec`] against the client's [`CollisionWorld`].
#[derive(Debug, Clone)]
pub struct ClientVehiclePredictor {
    /// Active data-driven vehicle definition registry (built-ins at `0`/`1`, custom defs at `2+`).
    registry: Arc<VehicleDefRegistry>,
    last_vehicle_ent: Option<i32>,
    last_predicted_origin: Vec3,
    pub(super) error_offset: Vec3,
    pub(super) last_error_time: i32,
    /// `(command_time, predicted hull origin)` of recent prediction passes, compared with the
    /// server's hull once it acknowledges that command.
    history: std::collections::VecDeque<(i32, Vec3)>,
    /// Distance between the server-acknowledged hull origin and what was predicted for the
    /// same command (`0` until measured). Logged at `etgold_cgame::vehpred=debug`.
    pub last_reconcile_error: f32,
    /// Number of `vmove` command steps executed on the most recent prediction pass (`0` on a
    /// full cache hit).
    pub last_vmove_steps: usize,
    /// Authoritative base key for [`Self::replay_seeded_base`] and [`Self::replay_ring`].
    replay_base_key: Option<VehicleReplayBaseKey>,
    /// Ground-contact-seeded snapshot base state for [`Self::replay_base_key`].
    replay_seeded_base: Option<VehicleMoveState>,
    /// Fixed-size backup ring (`CMD_BACKUP` slots) of cached `(input, state)` replay steps.
    replay_ring: VehicleReplayRing,
    /// Number of valid sequential steps in [`Self::replay_ring`] (`0..=CMD_BACKUP`).
    replay_ring_len: usize,
    /// Predicted state before the last replayed command (driver sub-tick blend source).
    tick_from: Option<VehicleMoveState>,
    /// Last presented driver state (no error offset): blend source when every command was
    /// acknowledged and nothing was replayed.
    last_tick_to: Option<VehicleMoveState>,
    /// `command_time` of the newest predicted tick fed to [`Self::suspension`].
    suspension_tick_time: i32,
    /// Cosmetic sprung body of the seated vehicle.
    suspension: VehicleSuspensionFx,
    suspension_from: SuspensionOffset,
    suspension_to: SuspensionOffset,
    /// Velocity feed-forward smoothing for seats riding the interpolated hull.
    ride_smoother: VehiclePoseSmoother,
    /// Whether the presentation follows prediction (`true`) or the interpolated hull.
    presentation_predicted: Option<bool>,
    pub(super) chase_pivot_z: Option<f32>,
    chase_pivot_z_vel: f32,
    pub(super) chase_arm: Option<f32>,
    last_chase_arm_trace: Option<CachedChaseArmTrace>,
    last_frame_time_ms: Option<f64>,
    /// Final `(viewangles, delta_angles)` produced by the most recent driver `vmove` replay so
    /// [`crate::predict::PredictionState`] inherits the exact per-command hull-relative yaw clamp.
    last_predicted_view: Option<(Vec3, [i32; 3])>,
}

impl Default for ClientVehiclePredictor {
    fn default() -> Self {
        Self {
            registry: Arc::clone(builtin_vehicle_registry()),
            last_vehicle_ent: None,
            last_predicted_origin: Vec3::ZERO,
            error_offset: Vec3::ZERO,
            last_error_time: 0,
            history: std::collections::VecDeque::new(),
            last_reconcile_error: 0.0,
            last_vmove_steps: 0,
            replay_base_key: None,
            replay_seeded_base: None,
            replay_ring: VehicleReplayRing::default(),
            replay_ring_len: 0,
            tick_from: None,
            last_tick_to: None,
            suspension_tick_time: 0,
            suspension: VehicleSuspensionFx::default(),
            suspension_from: SuspensionOffset::default(),
            suspension_to: SuspensionOffset::default(),
            ride_smoother: VehiclePoseSmoother::default(),
            presentation_predicted: None,
            chase_pivot_z: None,
            chase_pivot_z_vel: 0.0,
            chase_arm: None,
            last_chase_arm_trace: None,
            last_frame_time_ms: None,
            last_predicted_view: None,
        }
    }
}

impl ClientVehiclePredictor {
    /// Create a fresh [`ClientVehiclePredictor`] backed by built-in vehicle definitions.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace the active [`VehicleDefRegistry`] used for local prediction and seat resolution,
    /// invalidating any cached `vmove` replay chain when the registry changes.
    pub fn set_registry(&mut self, registry: Arc<VehicleDefRegistry>) {
        if !Arc::ptr_eq(&self.registry, &registry) {
            self.registry = registry;
            self.invalidate_replay_cache();
        }
    }

    /// Borrow the active [`VehicleDefRegistry`].
    #[must_use]
    pub const fn registry(&self) -> &Arc<VehicleDefRegistry> {
        &self.registry
    }

    /// Clear prediction reconciliation history (e.g. on map change or disembark).
    pub fn reset(&mut self) {
        self.last_vehicle_ent = None;
        self.last_predicted_origin = Vec3::ZERO;
        self.error_offset = Vec3::ZERO;
        self.last_error_time = 0;
        self.history.clear();
        self.last_reconcile_error = 0.0;
        self.last_vmove_steps = 0;
        self.invalidate_replay_cache();
        self.reset_presentation();
        self.presentation_predicted = None;
        self.last_frame_time_ms = None;
        self.last_predicted_view = None;
    }

    /// Clamped `(viewangles, delta_angles)` from the most recent driver `vmove` replay, if any.
    #[must_use]
    pub(crate) const fn last_predicted_view(&self) -> Option<(Vec3, [i32; 3])> {
        self.last_predicted_view
    }

    /// Drop the cached incremental `vmove` replay chain so the next driver pass replays from
    /// scratch.
    fn invalidate_replay_cache(&mut self) {
        self.replay_base_key = None;
        self.replay_seeded_base = None;
        for slot in &mut self.replay_ring.slots[..self.replay_ring_len] {
            *slot = None;
        }
        self.replay_ring_len = 0;
    }

    /// `true` when this predictor currently holds any active vehicle or replay cache state.
    #[must_use]
    pub(crate) const fn is_active(&self) -> bool {
        self.last_vehicle_ent.is_some()
            || self.replay_base_key.is_some()
            || self.presentation_predicted.is_some()
    }

    /// Settle the sprung body, snap the chase camera and drop sub-tick blend sources.
    fn reset_presentation(&mut self) {
        self.tick_from = None;
        self.last_tick_to = None;
        self.suspension_tick_time = i32::MIN;
        self.suspension.reset();
        self.suspension_from = SuspensionOffset::default();
        self.suspension_to = SuspensionOffset::default();
        self.ride_smoother.reset();
        self.chase_pivot_z = None;
        self.chase_pivot_z_vel = 0.0;
        self.chase_arm = None;
        self.last_chase_arm_trace = None;
    }

    /// Switch between presenting the predicted and the interpolated hull (resets on change).
    fn enter_presentation_mode(&mut self, predicted: bool) {
        if self.presentation_predicted != Some(predicted) {
            self.reset_presentation();
            self.presentation_predicted = Some(predicted);
        }
    }

    /// Seconds since the previous resolved frame (`0` on the first one, capped at 250 ms).
    ///
    /// Uses sub-millisecond render time so high-refresh displays (`>= 120 Hz`) advance
    /// [`VehiclePoseSmoother`], [`VehicleSuspensionFx`], and chase-pivot smoothing with smooth
    /// frame steps instead of integer-ms beats.
    fn frame_dt(&mut self, cg_time: i32, sub_ms: f32) -> f32 {
        let sub = if sub_ms.is_finite() {
            f64::from(sub_ms.clamp(0.0, 1.0))
        } else {
            0.0
        };
        let now_ms = f64::from(cg_time) + sub;
        let dt_ms = match self.last_frame_time_ms {
            None => {
                self.last_frame_time_ms = Some(now_ms);
                0.0
            }
            Some(prev) => {
                let delta = now_ms - prev;
                if delta < -250.0 {
                    // Server clock reset (e.g. map_restart / demo seek).
                    self.last_frame_time_ms = Some(now_ms);
                    0.0
                } else if delta <= 0.0 {
                    // Minor backwards clock nudge: keep `prev` monotonic and skip advancing.
                    0.0
                } else {
                    self.last_frame_time_ms = Some(now_ms);
                    delta.min(250.0)
                }
            }
        };
        (dt_ms * 0.001) as f32
    }

    #[allow(clippy::too_many_arguments)]
    fn predict_local_vehicle_with_snap_time(
        &mut self,
        ps: &PlayerState,
        entities: &[EntityState],
        unacked_cmds: &[UserCmd],
        world: &dyn CollisionWorld,
        world_ptr: usize,
        cfg: &VmoveConfig,
        cg_time: i32,
        snap_server_time: Option<i32>,
    ) -> Option<VehicleMoveState> {
        let Some(binding) = decode_player_vehicle_seat(ps) else {
            self.reset();
            return None;
        };

        let net = find_entity_by_num(entities, binding.vehicle_entity_num)
            .and_then(VehicleNetState::from_entity_state)?;
        let registry = Arc::clone(&self.registry);
        let def_id = decode_vehicle_def_id(&net)?;
        let spec = registry.get_spec(def_id)?;
        let mut base_state = net_state_to_vehicle_move_with_spec(&net, spec, ps.command_time);
        let seat = spec.seats.get(usize::from(binding.seat_index))?;

        if seat.role.is_driver() && !base_state.destroyed {
            let has_top_gunner = spec.seats.iter().enumerate().any(|(idx, s)| {
                s.role == SeatRole::Gunner && net.occupants.get(idx).copied().flatten().is_some()
            });
            let preserved_mg_aim = has_top_gunner.then_some(Vec3::new(
                base_state.top_mg_pitch,
                base_state.top_mg_yaw,
                0.0,
            ));
            let registry_ptr = Arc::as_ptr(&registry) as usize;
            let base_key = VehicleReplayBaseKey {
                snap_server_time,
                vehicle_entity_num: binding.vehicle_entity_num,
                def_id,
                registry_ptr,
                seat_index: binding.seat_index,
                base_state: base_state.clone(),
                has_top_gunner,
                delta_angles: ps.delta_angles,
                cfg: *cfg,
                world_ptr,
            };
            let cache_hit_base = self.replay_base_key.as_ref() == Some(&base_key)
                && self.replay_seeded_base.is_some();

            if !cache_hit_base {
                self.invalidate_replay_cache();
                // The wire has no ground contact: start from what the server most likely carries.
                seed_ground_contact_with_spec(
                    &mut base_state,
                    spec,
                    world,
                    binding.vehicle_entity_num,
                );
                if let Some(&(_, predicted)) = self
                    .history
                    .iter()
                    .find(|(time, _)| *time == ps.command_time)
                {
                    // The server disagreed with what we predicted for this command (e.g. a
                    // rate-limited command it skipped): hide the jump with `cg_errorDecay`-style
                    // smoothing, snapping only on gross mispredictions.
                    let delta = predicted - base_state.origin;
                    self.last_reconcile_error = delta.length();
                    if !self.last_reconcile_error.is_finite()
                        || self.last_reconcile_error >= VEHICLE_PREDICT_SNAP_DIST
                    {
                        self.error_offset = Vec3::ZERO;
                        self.reset_presentation();
                    } else if self.last_reconcile_error > 0.01 {
                        self.error_offset = self.smoothed_error_offset(cg_time) + delta;
                        self.last_error_time = cg_time;
                        // The prediction chain moved by `-delta`: keep the sprung body's chassis
                        // memory on the new chain so the correction does not jolt it.
                        self.suspension.shift(-delta);
                        if let Some(last) = &mut self.last_tick_to {
                            last.origin -= delta;
                        }
                    }
                    tracing::debug!(
                        target: "etgold_cgame::vehpred",
                        command_time = ps.command_time,
                        error = self.last_reconcile_error,
                        "vehicle prediction reconciled"
                    );
                }
                self.history.retain(|(time, _)| *time > ps.command_time);
                self.replay_base_key = Some(base_key);
                self.replay_seeded_base = Some(base_state);
            }

            // Server time went backwards (map restart): feed the sprung body afresh.
            if unacked_cmds
                .last()
                .is_some_and(|c| c.server_time < self.suspension_tick_time.saturating_sub(1000))
            {
                self.suspension_tick_time = i32::MIN;
            }

            let seeded_base_ref = self
                .replay_seeded_base
                .as_ref()
                .expect("seeded base populated");
            let tuning = suspension_tuning_for_spec(spec);
            let mut cur_command_time = seeded_base_ref.command_time;

            let mut step_idx: usize = 0;
            let mut matched_prefix = true;
            let mut last_cached_idx: Option<usize> = None;
            let mut prev_cached_idx: Option<usize> = None;
            let mut state: Option<VehicleMoveState> = None;
            let mut tick_from: Option<VehicleMoveState> = None;
            let mut vmove_steps: usize = 0;

            let mut delta_pitch = ps.delta_angles[0];
            let mut delta_yaw = ps.delta_angles[1];
            let mut cur_hull_yaw = seeded_base_ref.hull_angles.y;
            let mut last_view_angles: Option<Vec3> = None;
            let yaw_limits = seat.yaw_min_deg.zip(seat.yaw_max_deg);
            let (min_pitch_short, max_pitch_short) = {
                let lo = i32::from(angle2short(seat.pitch_min_deg)).clamp(-16000, 16000);
                let hi = i32::from(angle2short(seat.pitch_max_deg)).clamp(-16000, 16000);
                (lo.min(hi), lo.max(hi))
            };
            for cmd in unacked_cmds {
                if cmd.server_time <= cur_command_time {
                    continue;
                }
                let cmd_pitch = i32::from(cmd.angles[0] as i16);
                let mut pitch_short = i32::from(cmd_pitch.wrapping_add(delta_pitch) as i16);
                if !(min_pitch_short..=max_pitch_short).contains(&pitch_short) {
                    pitch_short = pitch_short.clamp(min_pitch_short, max_pitch_short);
                    delta_pitch = i32::from(pitch_short.wrapping_sub(cmd_pitch) as i16 as u16);
                }
                let cmd_yaw = i32::from(cmd.angles[1] as i16);
                let mut yaw_deg = short2angle(cmd_yaw.wrapping_add(delta_yaw) as i16);
                if let Some((yaw_min, yaw_max)) = yaw_limits {
                    let rel = shortest_deg_delta(cur_hull_yaw, yaw_deg);
                    if rel < yaw_min || rel > yaw_max {
                        let clamped_deg =
                            normalize_deg_360(cur_hull_yaw + rel.clamp(yaw_min, yaw_max));
                        let clamped_short = i32::from(angle2short(clamped_deg));
                        delta_yaw = i32::from(clamped_short.wrapping_sub(cmd_yaw) as i16 as u16);
                        yaw_deg = short2angle(clamped_short as i16);
                    }
                }
                let mut aim = Vec3::new(
                    short2angle(pitch_short as i16),
                    yaw_deg,
                    short2angle((cmd.angles[2].wrapping_add(ps.delta_angles[2])) as i16),
                );
                let input = VehicleMoveInput {
                    server_time: cmd.server_time,
                    forward_move: cmd.forward_move,
                    right_move: cmd.right_move,
                    up_move: cmd.up_move,
                    driver_aim_angles: aim,
                    has_driver: true,
                    top_gunner_aim_angles: preserved_mg_aim,
                };

                if matched_prefix
                    && step_idx < self.replay_ring_len
                    && let Some(cached) = self.replay_ring.slots[step_idx].as_ref()
                    && cached.input == input
                {
                    prev_cached_idx = last_cached_idx;
                    last_cached_idx = Some(step_idx);
                    cur_command_time = cached.state.command_time;
                    cur_hull_yaw = cached.state.hull_angles.y;
                    delta_yaw = cached.delta_yaw;
                    aim.y = short2angle(cmd_yaw.wrapping_add(delta_yaw) as i16);
                    last_view_angles = Some(aim);
                    step_idx += 1;
                    continue;
                }

                if matched_prefix {
                    matched_prefix = false;
                    let start = match last_cached_idx {
                        Some(idx) => self.replay_ring.slots[idx]
                            .as_ref()
                            .expect("matched cached step")
                            .state
                            .clone(),
                        None => self
                            .replay_seeded_base
                            .as_ref()
                            .expect("seeded base populated")
                            .clone(),
                    };
                    state = Some(start);
                    for slot in &mut self.replay_ring.slots[step_idx..self.replay_ring_len] {
                        *slot = None;
                    }
                    self.replay_ring_len = step_idx;
                }

                let st = state.as_mut().expect("state materialized on first miss");
                let before = st.clone();
                vmove_with_spec(st, &input, spec, world, binding.vehicle_entity_num, cfg);
                vmove_steps += 1;
                cur_command_time = st.command_time;
                cur_hull_yaw = st.hull_angles.y;
                if let Some((yaw_min, yaw_max)) = yaw_limits {
                    let rel = shortest_deg_delta(cur_hull_yaw, aim.y);
                    if rel < yaw_min || rel > yaw_max {
                        let clamped_deg =
                            normalize_deg_360(cur_hull_yaw + rel.clamp(yaw_min, yaw_max));
                        let clamped_short = i32::from(angle2short(clamped_deg));
                        delta_yaw = i32::from(clamped_short.wrapping_sub(cmd_yaw) as i16 as u16);
                        aim.y = short2angle(clamped_short as i16);
                    }
                }
                last_view_angles = Some(aim);
                // Each command tick is fed to the cosmetic sprung body exactly once, at its
                // fixed vmove step, so the bounce is identical at any render frame rate.
                if st.command_time > before.command_time
                    && st.command_time > self.suspension_tick_time
                {
                    let dt = (st.command_time - before.command_time) as f32 * 0.001;
                    self.suspension_from = self.suspension.offset();
                    self.suspension
                        .advance(&tuning, st.origin, st.hull_angles, dt);
                    self.suspension_to = self.suspension.offset();
                    self.suspension_tick_time = st.command_time;
                }
                tick_from = Some(before);
                if self
                    .history
                    .back()
                    .is_none_or(|(t, _)| *t < st.command_time)
                {
                    if self.history.len() >= 256 {
                        self.history.pop_front();
                    }
                    self.history.push_back((st.command_time, st.origin));
                }
                if step_idx < CMD_BACKUP {
                    self.replay_ring.slots[step_idx] = Some(VehicleReplayStep {
                        input,
                        state: st.clone(),
                        delta_yaw,
                    });
                    self.replay_ring_len = step_idx + 1;
                }
                step_idx += 1;
            }

            if matched_prefix && step_idx < self.replay_ring_len {
                for slot in &mut self.replay_ring.slots[step_idx..self.replay_ring_len] {
                    *slot = None;
                }
                self.replay_ring_len = step_idx;
            }

            let state = match state {
                Some(st) => st,
                None => match last_cached_idx {
                    Some(idx) => {
                        tick_from = Some(match prev_cached_idx {
                            Some(prev_idx) => self.replay_ring.slots[prev_idx]
                                .as_ref()
                                .expect("previous cached step")
                                .state
                                .clone(),
                            None => self
                                .replay_seeded_base
                                .as_ref()
                                .expect("seeded base populated")
                                .clone(),
                        });
                        self.replay_ring.slots[idx]
                            .as_ref()
                            .expect("last cached step")
                            .state
                            .clone()
                    }
                    None => self
                        .replay_seeded_base
                        .as_ref()
                        .expect("seeded base populated")
                        .clone(),
                },
            };

            self.last_vmove_steps = vmove_steps;
            // Nothing replayed (every command acknowledged): blend from the last presented
            // tick instead of holding the hull still for a frame.
            self.tick_from = tick_from.or_else(|| {
                self.last_tick_to.take().filter(|last| {
                    last.vehicle_type == state.vehicle_type
                        && last.command_time < state.command_time
                        && state.command_time - last.command_time <= 200
                })
            });
            self.last_tick_to = Some(state.clone());

            if self.last_vehicle_ent != Some(binding.vehicle_entity_num) {
                self.error_offset = Vec3::ZERO;
                self.last_error_time = cg_time;
            }
            self.last_vehicle_ent = Some(binding.vehicle_entity_num);
            self.last_predicted_origin = state.origin;
            self.last_predicted_view = last_view_angles
                .map(|angles| (angles, [delta_pitch, delta_yaw, ps.delta_angles[2]]));
            Some(state)
        } else {
            self.invalidate_replay_cache();
            self.last_vmove_steps = 0;
            self.last_vehicle_ent = Some(binding.vehicle_entity_num);
            self.error_offset = Vec3::ZERO;
            self.tick_from = None;
            self.last_predicted_view = None;
            // Responsive local aim preview for Tank Top MG gunner.
            if seat.role == SeatRole::Gunner
                && let Some(last_cmd) = unacked_cmds.last()
            {
                base_state.top_mg_pitch =
                    short2angle((last_cmd.angles[0].wrapping_add(ps.delta_angles[0])) as i16)
                        .clamp(seat.pitch_min_deg, seat.pitch_max_deg);
                let mut yaw =
                    short2angle((last_cmd.angles[1].wrapping_add(ps.delta_angles[1])) as i16);
                if let Some((lo, hi)) = seat.yaw_min_deg.zip(seat.yaw_max_deg) {
                    let base = spec.seat_yaw_reference_deg(&base_state, binding.seat_index);
                    let rel = shortest_deg_delta(base, yaw).clamp(lo, hi);
                    yaw = normalize_deg_360(base + rel);
                }
                base_state.top_mg_yaw = yaw;
            }
            Some(base_state)
        }
    }

    /// Resolve the local player's seated vehicle for this frame (`None` when on foot).
    ///
    /// Drivers replay `unacked_cmds` through [`vmove_with_spec`] against the client's ETGold World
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
        self.resolve_local_seat_with_snap_time(
            ps,
            snapshot_entities,
            rendered_entities,
            unacked_cmds,
            clipmap,
            cg_time,
            None,
        )
    }

    /// [`Self::resolve_local_seat`] tagged with the authoritative snapshot's `server_time` so the
    /// incremental `vmove` replay cache invalidates cleanly whenever a new snapshot arrives.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_local_seat_with_snap_time(
        &mut self,
        ps: &PlayerState,
        snapshot_entities: &[EntityState],
        rendered_entities: &[InterpolatedEntity],
        unacked_cmds: &[UserCmd],
        clipmap: &ClipMap,
        cg_time: i32,
        snap_server_time: Option<i32>,
    ) -> Option<LocalSeatedVehicle> {
        self.resolve_local_seat_with_colliders(
            ps,
            snapshot_entities,
            rendered_entities,
            unacked_cmds,
            clipmap,
            &[],
            cg_time,
            snap_server_time,
        )
    }

    /// Resolve a followed / observed player's seated vehicle from interpolated snapshot state at
    /// sub-millisecond render time `cg_time + sub_ms`, without replaying local user commands
    /// through `bg_vmove`.
    pub(crate) fn resolve_observed_seat(
        &mut self,
        ps: &PlayerState,
        snapshot_entities: &[EntityState],
        rendered_entities: &[InterpolatedEntity],
        clipmap: &ClipMap,
        cg_time: i32,
        sub_ms: f32,
    ) -> Option<LocalSeatedVehicle> {
        self.resolve_seat_inner(
            ps,
            snapshot_entities,
            rendered_entities,
            &[],
            clipmap,
            &[],
            cg_time,
            sub_ms,
            None,
            false,
        )
    }

    /// [`Self::resolve_local_seat_with_snap_time`] with the frame's dynamic entity colliders
    /// (destructible bridges like `millford_bridge`, other vehicles, inline brush movers) so
    /// client `bg_vmove` collides with the exact same world surfaces as the server.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_local_seat_with_colliders(
        &mut self,
        ps: &PlayerState,
        snapshot_entities: &[EntityState],
        rendered_entities: &[InterpolatedEntity],
        unacked_cmds: &[UserCmd],
        clipmap: &ClipMap,
        dynamic_colliders: &[DynamicEntityCollider],
        cg_time: i32,
        snap_server_time: Option<i32>,
    ) -> Option<LocalSeatedVehicle> {
        self.resolve_local_seat_with_colliders_sub_ms(
            ps,
            snapshot_entities,
            rendered_entities,
            unacked_cmds,
            clipmap,
            dynamic_colliders,
            cg_time,
            0.0,
            snap_server_time,
        )
    }

    /// [`Self::resolve_local_seat_with_colliders`] evaluated at sub-millisecond render time
    /// `cg_time + sub_ms`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_local_seat_with_colliders_sub_ms(
        &mut self,
        ps: &PlayerState,
        snapshot_entities: &[EntityState],
        rendered_entities: &[InterpolatedEntity],
        unacked_cmds: &[UserCmd],
        clipmap: &ClipMap,
        dynamic_colliders: &[DynamicEntityCollider],
        cg_time: i32,
        sub_ms: f32,
        snap_server_time: Option<i32>,
    ) -> Option<LocalSeatedVehicle> {
        self.resolve_seat_inner(
            ps,
            snapshot_entities,
            rendered_entities,
            unacked_cmds,
            clipmap,
            dynamic_colliders,
            cg_time,
            sub_ms,
            snap_server_time,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_seat_inner(
        &mut self,
        ps: &PlayerState,
        snapshot_entities: &[EntityState],
        rendered_entities: &[InterpolatedEntity],
        unacked_cmds: &[UserCmd],
        clipmap: &ClipMap,
        dynamic_colliders: &[DynamicEntityCollider],
        cg_time: i32,
        sub_ms: f32,
        snap_server_time: Option<i32>,
        predict_driver: bool,
    ) -> Option<LocalSeatedVehicle> {
        let Some(binding) = decode_player_vehicle_seat(ps) else {
            self.reset();
            return None;
        };
        let registry = Arc::clone(&self.registry);
        let interpolated = find_interpolated_by_num(rendered_entities, binding.vehicle_entity_num)
            .and_then(|ent| interpolated_vehicle_move_with_registry(ent, &registry));
        let snapshot = find_entity_by_num(snapshot_entities, binding.vehicle_entity_num)
            .and_then(VehicleNetState::from_entity_state)
            .and_then(|net| {
                net_state_to_vehicle_move_with_registry(&net, &registry, ps.command_time)
            });
        let def_id = interpolated
            .as_ref()
            .or(snapshot.as_ref())
            .map(|(id, _)| *id)?;
        let spec = registry.get_spec(def_id)?;
        let role = spec.seats.get(usize::from(binding.seat_index))?.role;

        let dt = self.frame_dt(cg_time, sub_ms);
        let view_angles = cmd_view_angles(ps, unacked_cmds);
        if self.last_vehicle_ent != Some(binding.vehicle_entity_num) {
            tracing::info!(
                target: "etgold_cgame::vehpred",
                vehicle = binding.vehicle_entity_num,
                def_id = def_id.0,
                seat = binding.seat_index,
                ?role,
                vmove_prediction = predict_driver
                    && role.is_driver()
                    && clipmap.egw_world().is_some(),
                "local player seated in vehicle"
            );
            self.reset_presentation();
        }
        if predict_driver && role.is_driver() && clipmap.egw_world().is_some() {
            // Exclude infantry `CONTENTS_BODY` temp boxes (vehicles crush infantry rather than
            // colliding with them, matching server `vmove`), while keeping solid objective spans
            // (e.g. destructible bridges), other vehicle hulls, and inline brush movers.
            let vehicle_colliders: Vec<DynamicEntityCollider> = dynamic_colliders
                .iter()
                .copied()
                .filter(|c| match *c {
                    DynamicEntityCollider::TempBox { contents, .. } => {
                        (contents & CONTENTS_BODY) == 0
                    }
                    DynamicEntityCollider::InlineModel { .. }
                    | DynamicEntityCollider::OrientedBox { .. } => true,
                })
                .collect();
            let world = CompositeWorld {
                clipmap,
                entities: &vehicle_colliders,
            };
            let world_ptr = std::ptr::from_ref(clipmap) as usize;
            self.enter_presentation_mode(true);
            if let Some(mut state) = self.predict_local_vehicle_with_snap_time(
                ps,
                snapshot_entities,
                unacked_cmds,
                &world,
                world_ptr,
                &VmoveConfig::default(),
                cg_time,
                snap_server_time,
            ) {
                let error = self.smoothed_error_offset(cg_time);
                state.origin += error;
                let from = self.tick_from.clone().map_or_else(
                    || state.clone(),
                    |mut from| {
                        from.origin += error;
                        from
                    },
                );
                let presentation_view = self
                    .last_predicted_view
                    .map_or(view_angles, |(angles, _)| angles);
                let presentation = self.finish_presentation(
                    from,
                    state.clone(),
                    spec,
                    binding.seat_index,
                    presentation_view,
                    clipmap,
                    cg_time,
                    sub_ms,
                    dt,
                );
                return Some(LocalSeatedVehicle {
                    vehicle_entity_num: binding.vehicle_entity_num,
                    def_id,
                    spec: Arc::new(spec.clone()),
                    seat_index: binding.seat_index,
                    role,
                    state,
                    predicted: true,
                    presentation,
                });
            }
        }
        self.enter_presentation_mode(false);
        self.invalidate_replay_cache();
        self.last_vmove_steps = 0;
        self.last_vehicle_ent = Some(binding.vehicle_entity_num);
        self.last_predicted_view = None;
        let (_, mut state) = interpolated.or(snapshot)?;
        // Responsive local aim preview for mounted top-MG gunners.
        if role == SeatRole::Gunner
            && let Some(last_cmd) = unacked_cmds.last()
            && let Some(seat) = spec.seats.get(usize::from(binding.seat_index))
        {
            state.top_mg_pitch =
                short2angle((last_cmd.angles[0].wrapping_add(ps.delta_angles[0])) as i16)
                    .clamp(seat.pitch_min_deg, seat.pitch_max_deg);
            let mut yaw = short2angle((last_cmd.angles[1].wrapping_add(ps.delta_angles[1])) as i16);
            if let Some((lo, hi)) = seat.yaw_min_deg.zip(seat.yaw_max_deg) {
                let base = spec.seat_yaw_reference_deg(&state, binding.seat_index);
                let rel = shortest_deg_delta(base, yaw).clamp(lo, hi);
                yaw = normalize_deg_360(base + rel);
            }
            state.top_mg_yaw = yaw;
        }
        // Riding the interpolated hull: carry it with its networked velocity and bleed out the
        // uneven snapshot-to-snapshot steps, then hang the sprung body on the smoothed chassis.
        let (origin, hull_angles) =
            self.ride_smoother
                .update(state.origin, state.hull_angles, state.velocity, dt);
        let mut ride = state.clone();
        ride.origin = origin;
        ride.hull_angles = hull_angles;
        let tuning = suspension_tuning_for_spec(spec);
        self.suspension.advance(&tuning, origin, hull_angles, dt);
        self.suspension_from = self.suspension.offset();
        self.suspension_to = self.suspension_from;
        let presentation = self.finish_presentation(
            ride.clone(),
            ride,
            spec,
            binding.seat_index,
            view_angles,
            clipmap,
            cg_time,
            sub_ms,
            dt,
        );
        Some(LocalSeatedVehicle {
            vehicle_entity_num: binding.vehicle_entity_num,
            def_id,
            spec: Arc::new(spec.clone()),
            seat_index: binding.seat_index,
            role,
            state,
            predicted: false,
            presentation,
        })
    }

    /// Build this frame's [`VehiclePresentation`] and advance the chase-camera smoothing: the
    /// pivot height rides the chassis' vertical velocity and eases terrain pops in critically
    /// damped; the arm length chases the obstruction trace fast inwards and slowly outwards.
    #[allow(clippy::too_many_arguments)]
    fn finish_presentation(
        &mut self,
        from: VehicleMoveState,
        to: VehicleMoveState,
        spec: &DynamicVehicleSpec,
        seat_index: u8,
        view_angles: Vec3,
        clipmap: &ClipMap,
        cg_time: i32,
        sub_ms: f32,
        dt: f32,
    ) -> VehiclePresentation {
        let mut presentation = VehiclePresentation {
            from,
            to,
            suspension_from: self.suspension_from,
            suspension_to: self.suspension_to,
            chase_pivot_z: 0.0,
            chase_arm: 1.0,
            chase_arm_trace: None,
        };
        let (chassis, suspension) = presentation.sample(cg_time, sub_ms);
        let target_z = chassis.origin.z;
        let pivot_z = match self.chase_pivot_z {
            Some(z) if (target_z - z).abs() < CHASE_PIVOT_SNAP_DIST => {
                if dt > 0.0 {
                    let vz = if chassis.velocity.z.is_finite() {
                        chassis.velocity.z.clamp(-2000.0, 2000.0)
                    } else {
                        0.0
                    };
                    smooth_damp(
                        z + vz * dt,
                        target_z,
                        &mut self.chase_pivot_z_vel,
                        CHASE_PIVOT_SMOOTH_SEC,
                        dt,
                    )
                } else {
                    z
                }
            }
            _ => {
                self.chase_pivot_z_vel = 0.0;
                target_z
            }
        };
        let pivot_z = if pivot_z.is_finite() {
            pivot_z
        } else {
            self.chase_pivot_z_vel = 0.0;
            target_z
        };
        self.chase_pivot_z = Some(pivot_z);
        presentation.chase_pivot_z = pivot_z;

        let bounce = if suspension.heave.is_finite() {
            suspension.heave * CHASE_CAM_SUSPENSION_FOLLOW
        } else {
            0.0
        };
        let pivot = Vec3::new(
            chassis.origin.x,
            chassis.origin.y,
            pivot_z + CHASE_CAM_UP_OFFSET + bounce,
        );
        let chase_angles = clamp_seat_view_angles(
            spec,
            &chassis,
            seat_index,
            view_angles,
            VehicleCameraMode::ThirdPerson,
        );
        let fwd = chase_arm_direction(chase_angles);
        let trace = self
            .last_chase_arm_trace
            .filter(|c| c.matches(clipmap, pivot, fwd, CHASE_ARM_CACHE_FRAME_PIVOT_EPS_SQ))
            .unwrap_or_else(|| CachedChaseArmTrace {
                pivot,
                fwd,
                clipmap_ptr: std::ptr::from_ref(clipmap) as usize,
                fraction: chase_arm_fraction(clipmap, pivot, fwd),
            });
        self.last_chase_arm_trace = Some(trace);
        presentation.chase_arm_trace = Some(trace);
        let target_arm = trace.fraction;
        let arm = match self.chase_arm {
            Some(arm) if arm.is_finite() => {
                let tau = if target_arm < arm {
                    CHASE_ARM_IN_SEC
                } else {
                    CHASE_ARM_OUT_SEC
                };
                arm + (target_arm - arm) * exp_blend(dt, tau)
            }
            _ => target_arm,
        };
        self.chase_arm = Some(arm);
        presentation.chase_arm = arm;
        presentation
    }

    /// Remaining reconciliation offset (Z-up Quake units) at `cg_time`, eased to zero over
    /// [`VEHICLE_ERROR_DECAY_MS`] with a smoothstep (no velocity kink at either end); applied
    /// only to the camera and visuals.
    #[must_use]
    pub fn smoothed_error_offset(&self, cg_time: i32) -> Vec3 {
        let elapsed = cg_time.saturating_sub(self.last_error_time).max(0) as f32;
        let s = (elapsed / VEHICLE_ERROR_DECAY_MS as f32).clamp(0.0, 1.0);
        let remaining = 1.0 - s * s * (3.0 - 2.0 * s);
        if remaining > 0.0 {
            self.error_offset * remaining
        } else {
            Vec3::ZERO
        }
    }
}

/// The local player's latest view angles: the newest usercmd plus `delta_angles`.
fn cmd_view_angles(ps: &PlayerState, cmds: &[UserCmd]) -> Vec3 {
    cmds.last().map_or(ps.viewangles, |cmd| {
        Vec3::new(
            short2angle((cmd.angles[0].wrapping_add(ps.delta_angles[0])) as i16),
            short2angle((cmd.angles[1].wrapping_add(ps.delta_angles[1])) as i16),
            short2angle((cmd.angles[2].wrapping_add(ps.delta_angles[2])) as i16),
        )
    })
}

/// Seed `grounded` / `ground_normal` of a snapshot vehicle before replaying driver commands.
///
/// Neither is on the wire. The raycast-suspension `bg_vmove` recomputes both every step (they
/// are outputs, so replay stays bit-identical either way), but the replay base state is also
/// what the client presents when every command is acknowledged, and an earlier `vmove` used the
/// previous step's contact to pick its ground-probe reach. A hull resting on driveable ground
/// starts grounded like the server's; one hanging higher starts airborne, which is what the
/// server carries while a vehicle falls.
pub(super) fn seed_ground_contact_with_spec(
    state: &mut VehicleMoveState,
    spec: &DynamicVehicleSpec,
    world: &dyn CollisionWorld,
    pass_entity_num: i32,
) {
    let tr = world.trace_world_and_entities(
        state.origin + Vec3::new(0.0, 0.0, 2.0),
        state.origin - Vec3::new(0.0, 0.0, SEED_GROUND_REACH),
        spec.hull_mins,
        spec.hull_maxs,
        pass_entity_num,
        MASK_PLAYERSOLID,
        false,
    );
    if tr.start_solid || tr.all_solid {
        state.grounded = true;
        return;
    }
    state.grounded = tr.fraction < 1.0 && tr.plane_normal.z >= 0.6;
    if state.grounded && tr.plane_normal.is_finite() {
        state.ground_normal = tr.plane_normal.normalize_or(Vec3::Z);
    }
}
