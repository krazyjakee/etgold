//! Client-side (`etgold-cgame`) drivable vehicle prediction, seat-parented entity pose resolution,
//! camera calculation, and pure-Rust vehicle HUD view-model (issue #58 / plan §7b.3).
//!
//! Strictly pure Rust (Bevy-free) in native id Tech 3 **Z-up `f32`** Quake units.
//!
//! Presentation (#86): the camera and the hull renderer share [`VehiclePresentation`]: the
//! driver's predicted hull blended between its last two command ticks, or the pose-smoothed
//! interpolated hull for other seats, plus a client-only cosmetic sprung body
//! ([`VehicleSuspensionFx`]) and a smoothed chase-camera pivot / collision arm.

mod motion;

use std::sync::{Arc, LazyLock};

use etgold_net::{
    CMD_BACKUP, EntityState, PlayerState, UserCmd, VehicleNetState, decode_entity_vehicle_def_id,
    decode_entity_vehicle_seat, decode_player_vehicle_seat, short2angle,
    vehicle_def_id_from_wire_u8,
};
use etgold_physics::{
    ClipMap, CollisionWorld, DynamicVehicleSpec, MASK_PLAYERSOLID, MASK_SOLID, SeatRole,
    SeatWorldPose, VehicleDefId, VehicleDefRegistry, VehicleMoveInput, VehicleMoveState,
    VehicleType, VmoveConfig, angle_vectors, shortest_deg_delta,
    vehicle_seat_world_transform_with_spec, vmove_with_spec,
};
use glam::Vec3;
pub use motion::{
    POSE_SMOOTH_ANGLE_SEC, POSE_SMOOTH_POSITION_SEC, POSE_SMOOTH_RATE_SEC, POSE_SMOOTH_SNAP_DEG,
    POSE_SMOOTH_SNAP_DIST, SUSPENSION_STEP_SEC, SuspensionOffset, SuspensionTuning,
    TANK_SUSPENSION, TRUCK_SUSPENSION, VehiclePoseSmoother, VehicleSuspensionFx, exp_blend,
    lerp_vehicle_state, smooth_damp, suspension_tuning, suspension_tuning_for_spec,
};

use crate::interp::InterpolatedEntity;

/// Shared read-only built-in vehicle registry (`tank` = 0, `transport_truck` = 1) reused by legacy
/// helpers that do not accept an explicit [`VehicleDefRegistry`].
static BUILTIN_VEHICLE_REGISTRY: LazyLock<Arc<VehicleDefRegistry>> =
    LazyLock::new(|| Arc::new(VehicleDefRegistry::with_builtins()));

/// Borrow the cached built-in [`VehicleDefRegistry`] (`tank` and `transport_truck`).
#[must_use]
pub fn builtin_vehicle_registry() -> &'static Arc<VehicleDefRegistry> {
    &BUILTIN_VEHICLE_REGISTRY
}

/// Conversion factor from id Tech 3 units/sec to km/h (`32 id units ≈ 1 meter`, `1 m/s = 3.6 km/h`).
const QUAKE_UNITS_PER_SEC_TO_KMH: f32 = 3.6 / 32.0;

/// Distance (Quake units) behind the vehicle in third-person chase camera mode.
const CHASE_CAM_BACK_DIST: f32 = 310.0;

/// Vertical elevation offset (Quake units) above the vehicle origin in third-person chase mode,
/// clearing the original Churchill turret roof and top-mounted MG nest.
const CHASE_CAM_UP_OFFSET: f32 = 142.0;

/// Smoothing time (s) of the chase-camera pivot height: after riding the hull's vertical
/// velocity, terrain pops / ground snaps are eased in critically damped (#86).
pub const CHASE_PIVOT_SMOOTH_SEC: f32 = 0.16;

/// Pivot height errors beyond this (Quake units) snap the chase camera (respawn / teleport).
const CHASE_PIVOT_SNAP_DIST: f32 = 160.0;

/// Time constant (s) of the chase arm pulling in toward a nearer obstruction. The live trace
/// still clamps the arm instantly, so the camera never ends up inside geometry.
pub const CHASE_ARM_IN_SEC: f32 = 0.05;

/// Time constant (s) of the chase arm easing back out once an obstruction clears, so terrain
/// grazing behind the hull does not pump the camera in and out.
pub const CHASE_ARM_OUT_SEC: f32 = 0.45;

/// Fraction of the cosmetic sprung-body heave the chase camera follows.
pub const CHASE_CAM_SUSPENSION_FOLLOW: f32 = 0.35;

/// Maximum chase-pivot drift (Quake units²) within which [`local_vehicle_view`] reuses the
/// chase-arm obstruction trace computed during [`VehiclePresentation`] construction
/// (`0.5² = 0.25`, well inside the 6-unit trace box half-extent).
const CHASE_ARM_CACHE_VIEW_PIVOT_EPS_SQ: f32 = 0.25;

/// Tighter chase-pivot drift (Quake units²) within which `finish_presentation` reuses the
/// previous frame's chase-arm trace (`0.1² = 0.01`) on stationary/parked frames.
const CHASE_ARM_CACHE_FRAME_PIVOT_EPS_SQ: f32 = 0.01;

/// Minimum cosine similarity between chase look directions for reusing a cached trace
/// (`cos(0.25°) ≈ 0.99999`).
const CHASE_ARM_CACHE_DIR_COS: f32 = 0.999_99;

/// Ground contact reach (Quake units) used to seed `grounded` before replaying driver commands,
/// so a hull resting on the ground starts grounded (as the server carries it).
const SEED_GROUND_REACH: f32 = 4.0;

/// Minimum reconciliation mismatch (Quake units) before snapping/smoothing driver prediction error.
const VEHICLE_PREDICT_SNAP_DIST: f32 = 192.0;

/// Window (ms) over which a driver reconciliation error is eased out (`cg_errorDecay`). The
/// decay follows a smoothstep so the correction starts and ends without a velocity kink.
pub const VEHICLE_ERROR_DECAY_MS: i32 = 150;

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
    pub label: String,
    /// Seat functional role.
    pub role: SeatRole,
    /// Optional mounted weapon slot operated by this seat (`"main_cannon"`, `"top_mg"`).
    pub weapon_slot: Option<String>,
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
    /// Active data-driven vehicle definition ID (`0 = tank`, `1 = transport_truck`, `2+ = custom`).
    pub def_id: VehicleDefId,
    /// Canonical lowercase vehicle definition name (e.g. `"tank"`, `"willys_jeep"`).
    pub def_name: String,
    /// Legacy/fallback drivetrain archetype (`Tank` for tracked, `TransportTruck` for wheeled).
    pub vehicle_type: VehicleType,
    /// Team affiliation (`0 = Neutral`, `1 = Axis`, `2 = Allies`).
    pub team_num: i32,
    /// Display name (e.g. `"Battle Tank"`, `"Transport Truck"`, `"Willys Jeep"`).
    pub display_name: String,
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

/// Decode the wire [`VehicleDefId`] carried inside a [`VehicleNetState`].
#[must_use]
pub const fn decode_vehicle_def_id(net: &VehicleNetState) -> Option<VehicleDefId> {
    match vehicle_def_id_from_wire_u8(net.vehicle_type_id) {
        Some(raw) => Some(VehicleDefId(raw)),
        None => None,
    }
}

/// Legacy/fallback [`VehicleType`] for any [`DynamicVehicleSpec`] (preserves exact built-ins and
/// maps custom tracked/wheeled definitions to `Tank`/`TransportTruck`).
#[must_use]
pub const fn fallback_vehicle_type_for_spec(spec: &DynamicVehicleSpec) -> VehicleType {
    match spec.legacy_vehicle_type {
        Some(vtype) => vtype,
        None if spec.tracked => VehicleType::Tank,
        None => VehicleType::TransportTruck,
    }
}

/// Convert a decoded [`VehicleNetState`] into a [`VehicleMoveState`] suitable for `bg_vmove`
/// prediction or seat-transform evaluation (built-in Tank / Transport Truck archetypes only;
/// see [`net_state_to_vehicle_move_with_registry`] for data-driven custom definitions).
///
/// Ground contact is not on the wire: `grounded` starts `false` here and driver prediction
/// re-seeds it from the collision world before replaying commands (see
/// [`ClientVehiclePredictor::predict_local_vehicle`]).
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

impl LocalSeatedVehicle {
    /// World pose of the local player's seat.
    #[must_use]
    pub fn seat_pose(&self) -> Option<SeatWorldPose> {
        vehicle_seat_world_transform_with_spec(&self.state, &self.spec, self.seat_index)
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

/// Cached result of [`chase_arm_fraction`] so `finish_presentation` and [`local_vehicle_view`]
/// avoid issuing duplicate `ClipMap::box_trace` calls on the same frame/pose.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CachedChaseArmTrace {
    pivot: Vec3,
    fwd: Vec3,
    clipmap_ptr: usize,
    fraction: f32,
}

impl CachedChaseArmTrace {
    #[inline]
    fn matches(&self, clipmap: &ClipMap, pivot: Vec3, fwd: Vec3, pivot_eps_sq: f32) -> bool {
        self.clipmap_ptr == std::ptr::from_ref(clipmap) as usize
            && self.fraction.is_finite()
            && pivot.is_finite()
            && fwd.is_finite()
            && (pivot - self.pivot).length_squared() <= pivot_eps_sq
            && fwd.dot(self.fwd) >= CHASE_ARM_CACHE_DIR_COS
    }
}

/// Presentation-only pose of the seated vehicle shared by the camera and the hull renderer
/// (#86). Prediction and the server never see it.
#[derive(Debug, Clone, PartialEq)]
pub struct VehiclePresentation {
    /// Chassis pose one command tick before [`Self::to`] (driver), or equal to it (other seats).
    pub from: VehicleMoveState,
    /// Latest chassis pose: the predicted state (driver) or the pose-smoothed interpolated hull.
    pub to: VehicleMoveState,
    /// Sprung-body offset at [`Self::from`].
    pub suspension_from: SuspensionOffset,
    /// Sprung-body offset at [`Self::to`].
    pub suspension_to: SuspensionOffset,
    /// Smoothed world Z of the chase-camera pivot base (hull origin height).
    pub chase_pivot_z: f32,
    /// Eased chase-arm length fraction (`0..=1`): pulls in fast, eases out slowly.
    pub chase_arm: f32,
    /// Cached chase-arm obstruction trace from `finish_presentation` (reused by
    /// [`local_vehicle_view`] when the pose, look direction, and clipmap match).
    chase_arm_trace: Option<CachedChaseArmTrace>,
}

impl VehiclePresentation {
    /// A presentation holding `state` still (no blending, settled body, unobstructed arm).
    #[must_use]
    pub fn still(state: &VehicleMoveState) -> Self {
        Self {
            from: state.clone(),
            to: state.clone(),
            suspension_from: SuspensionOffset::default(),
            suspension_to: SuspensionOffset::default(),
            chase_pivot_z: state.origin.z,
            chase_arm: 1.0,
            chase_arm_trace: None,
        }
    }

    /// Blend factor from [`Self::from`] to [`Self::to`] at render time `time_ms + sub_ms`: the
    /// view trails the newest command tick by one tick (`LocalTickInterp`), so consecutive
    /// 8 ms vmove steps are drawn continuously at any render rate.
    #[must_use]
    pub fn blend_alpha(&self, time_ms: i32, sub_ms: f32) -> f32 {
        let span = self.to.command_time.saturating_sub(self.from.command_time);
        if span <= 0 || span > 200 {
            return 1.0;
        }
        let sub = if sub_ms.is_finite() {
            sub_ms.clamp(0.0, 1.0)
        } else {
            0.0
        };
        // Integer milliseconds first: `f32` cannot resolve a tick at ~1e9 ms server times.
        let since = time_ms.saturating_sub(self.to.command_time) as f32 + sub;
        (since / span as f32).clamp(0.0, 1.0)
    }

    /// Unsprung chassis pose and sprung-body offset at render time `time_ms + sub_ms`.
    #[must_use]
    pub fn sample(&self, time_ms: i32, sub_ms: f32) -> (VehicleMoveState, SuspensionOffset) {
        let alpha = self.blend_alpha(time_ms, sub_ms);
        (
            lerp_vehicle_state(&self.from, &self.to, alpha),
            self.suspension_from.lerp(self.suspension_to, alpha),
        )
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
    delta_angles: [i32; 3],
    cfg: VmoveConfig,
    world_ptr: usize,
}

/// One cached `vmove` replay step inside [`VehicleReplayRing`].
#[derive(Debug, Clone)]
struct VehicleReplayStep {
    input: VehicleMoveInput,
    state: VehicleMoveState,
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
    error_offset: Vec3,
    last_error_time: i32,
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
    chase_pivot_z: Option<f32>,
    chase_pivot_z_vel: f32,
    chase_arm: Option<f32>,
    last_chase_arm_trace: Option<CachedChaseArmTrace>,
    last_frame_time: Option<i32>,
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
            last_frame_time: None,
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
        self.last_frame_time = None;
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
    fn frame_dt(&mut self, cg_time: i32) -> f32 {
        let dt = self
            .last_frame_time
            .map_or(0, |t| cg_time.saturating_sub(t).clamp(0, 250));
        self.last_frame_time = Some(cg_time);
        dt as f32 * 0.001
    }

    /// Predict the local player's occupied vehicle state from the latest snapshot `ps` +
    /// `entities` and any unacknowledged `UserCmd`s (`cmd.server_time > ps.command_time`).
    ///
    /// - When the local player occupies a driver seat (`SeatRole::Driver` or
    ///   `SeatRole::DriverGunner`), replays unacknowledged commands through deterministic
    ///   [`vmove_with_spec`] against `world` so driving feels instant and matches server authority.
    ///   Between snapshots, previously simulated commands are served from the `CMD_BACKUP`
    ///   replay cache so only newly recorded commands run `vmove`.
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
        self.predict_local_vehicle_with_snap_time(
            ps,
            entities,
            unacked_cmds,
            world,
            cfg,
            cg_time,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn predict_local_vehicle_with_snap_time(
        &mut self,
        ps: &PlayerState,
        entities: &[EntityState],
        unacked_cmds: &[UserCmd],
        world: &dyn CollisionWorld,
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
            let world_ptr = std::ptr::from_ref(world).cast::<()>() as usize;
            let registry_ptr = Arc::as_ptr(&registry) as usize;
            let base_key = VehicleReplayBaseKey {
                snap_server_time,
                vehicle_entity_num: binding.vehicle_entity_num,
                def_id,
                registry_ptr,
                seat_index: binding.seat_index,
                base_state: base_state.clone(),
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

            for cmd in unacked_cmds {
                if cmd.server_time <= cur_command_time {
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

                if matched_prefix
                    && step_idx < self.replay_ring_len
                    && let Some(cached) = self.replay_ring.slots[step_idx].as_ref()
                    && cached.input == input
                {
                    prev_cached_idx = last_cached_idx;
                    last_cached_idx = Some(step_idx);
                    cur_command_time = cached.state.command_time;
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
            Some(state)
        } else {
            self.invalidate_replay_cache();
            self.last_vmove_steps = 0;
            self.last_vehicle_ent = Some(binding.vehicle_entity_num);
            self.error_offset = Vec3::ZERO;
            self.tick_from = None;
            // Responsive local aim preview for Tank Top MG gunner.
            if seat.role == SeatRole::Gunner
                && let Some(last_cmd) = unacked_cmds.last()
            {
                base_state.top_mg_pitch =
                    short2angle((last_cmd.angles[0].wrapping_add(ps.delta_angles[0])) as i16)
                        .clamp(seat.pitch_min_deg, seat.pitch_max_deg);
                base_state.top_mg_yaw =
                    short2angle((last_cmd.angles[1].wrapping_add(ps.delta_angles[1])) as i16);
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

        let dt = self.frame_dt(cg_time);
        let view_angles = cmd_view_angles(ps, unacked_cmds);
        if self.last_vehicle_ent != Some(binding.vehicle_entity_num) {
            tracing::info!(
                target: "etgold_cgame::vehpred",
                vehicle = binding.vehicle_entity_num,
                def_id = def_id.0,
                seat = binding.seat_index,
                ?role,
                vmove_prediction = role.is_driver() && clipmap.egw_world().is_some(),
                "local player seated in vehicle"
            );
            self.reset_presentation();
        }
        if role.is_driver()
            && let Some(world) = clipmap.egw_world()
        {
            self.enter_presentation_mode(true);
            if let Some(mut state) = self.predict_local_vehicle_with_snap_time(
                ps,
                snapshot_entities,
                unacked_cmds,
                world,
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
                let presentation = self.finish_presentation(
                    from,
                    state.clone(),
                    view_angles,
                    clipmap,
                    cg_time,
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
        let (_, mut state) = interpolated.or(snapshot)?;
        // Responsive local aim preview for mounted top-MG gunners.
        if role == SeatRole::Gunner
            && let Some(last_cmd) = unacked_cmds.last()
            && let Some(seat) = spec.seats.get(usize::from(binding.seat_index))
        {
            state.top_mg_pitch =
                short2angle((last_cmd.angles[0].wrapping_add(ps.delta_angles[0])) as i16)
                    .clamp(seat.pitch_min_deg, seat.pitch_max_deg);
            state.top_mg_yaw =
                short2angle((last_cmd.angles[1].wrapping_add(ps.delta_angles[1])) as i16);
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
        let presentation =
            self.finish_presentation(ride.clone(), ride, view_angles, clipmap, cg_time, dt);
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
    fn finish_presentation(
        &mut self,
        from: VehicleMoveState,
        to: VehicleMoveState,
        view_angles: Vec3,
        clipmap: &ClipMap,
        cg_time: i32,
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
        let (chassis, suspension) = presentation.sample(cg_time, 0.0);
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
        let fwd = chase_arm_direction(view_angles);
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
fn seed_ground_contact_with_spec(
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

/// Unit vector from the chase pivot toward the camera's look direction (orbit pitch clamped
/// so the arm never dives into the ground behind the hull when aiming upward).
fn chase_arm_direction(view_angles: Vec3) -> Vec3 {
    let pitch = if view_angles.x.is_finite() {
        view_angles.x.clamp(-14.0, 24.0)
    } else {
        0.0
    };
    let yaw = if view_angles.y.is_finite() {
        view_angles.y
    } else {
        0.0
    };
    let (fwd, _, _) = angle_vectors(Vec3::new(pitch, yaw, 0.0));
    fwd
}

/// Unobstructed fraction (`0..=1`) of the chase arm from `pivot` back along `-fwd`.
fn chase_arm_fraction(clipmap: &ClipMap, pivot: Vec3, fwd: Vec3) -> f32 {
    if !pivot.is_finite() {
        return 0.0;
    }
    let desired = pivot - fwd * CHASE_CAM_BACK_DIST;
    let tr = clipmap.box_trace(
        pivot,
        desired,
        Vec3::splat(-6.0),
        Vec3::splat(6.0),
        0,
        MASK_SOLID,
    );
    if tr.start_solid || tr.all_solid || !tr.fraction.is_finite() {
        0.0
    } else {
        tr.fraction.clamp(0.0, 1.0)
    }
}

/// Compute the Z-up camera pose for a player seated in `vehicle` at `seat_index` (built-in
/// archetypes; see [`compute_vehicle_camera_with_spec`] for any data-driven definition).
#[must_use]
pub fn compute_vehicle_camera(
    vehicle: &VehicleMoveState,
    seat_index: u8,
    player_aim_deg: Vec3,
    mode: VehicleCameraMode,
    world: Option<&dyn CollisionWorld>,
    vehicle_entity_num: i32,
) -> Option<VehicleCameraPose> {
    let def_id = VehicleDefId::from_vehicle_type(vehicle.vehicle_type);
    let spec = builtin_vehicle_registry().get_spec(def_id)?;
    compute_vehicle_camera_with_spec(
        vehicle,
        spec,
        seat_index,
        player_aim_deg,
        mode,
        world,
        vehicle_entity_num,
    )
}

/// Compute the Z-up camera pose for a player seated in any data-driven vehicle `spec` at
/// `seat_index`.
#[must_use]
pub fn compute_vehicle_camera_with_spec(
    vehicle: &VehicleMoveState,
    spec: &DynamicVehicleSpec,
    seat_index: u8,
    player_aim_deg: Vec3,
    mode: VehicleCameraMode,
    world: Option<&dyn CollisionWorld>,
    vehicle_entity_num: i32,
) -> Option<VehicleCameraPose> {
    let seat = spec.seats.get(usize::from(seat_index))?;
    let pose = vehicle_seat_world_transform_with_spec(vehicle, spec, seat_index)?;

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

/// Camera for the local seated player at render time `time_ms + sub_ms`: the seat's eye on the
/// rendered (sprung, sub-tick blended) hull in first person, or a chase camera behind the hull
/// in third person, looking along the player's own view angles.
///
/// The chase pivot uses the smoothed pivot height of [`VehiclePresentation::chase_pivot_z`]
/// plus a damped share of the body bounce; the arm is pulled in front of world geometry by a
/// live box trace against `clipmap` (instantly) and eases back out via
/// [`VehiclePresentation::chase_arm`].
#[must_use]
pub fn local_vehicle_view(
    seated: &LocalSeatedVehicle,
    view_angles_deg: Vec3,
    mode: VehicleCameraMode,
    clipmap: &ClipMap,
    time_ms: i32,
    sub_ms: f32,
) -> Option<VehicleCameraPose> {
    let seat = seated.spec.seats.get(usize::from(seated.seat_index))?;
    let (chassis, suspension) = seated.presentation_at(time_ms, sub_ms);
    let body = suspension.apply_for_spec(&chassis, &seated.spec);
    let pose = vehicle_seat_world_transform_with_spec(&body, &seated.spec, seated.seat_index)?;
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
            let presentation = &seated.presentation;
            let base_z = if presentation.chase_pivot_z.is_finite() {
                presentation.chase_pivot_z
            } else {
                chassis.origin.z
            };
            let bounce = if suspension.heave.is_finite() {
                suspension.heave * CHASE_CAM_SUSPENSION_FOLLOW
            } else {
                0.0
            };
            let pivot = Vec3::new(
                chassis.origin.x,
                chassis.origin.y,
                base_z + CHASE_CAM_UP_OFFSET + bounce,
            );
            let fwd = chase_arm_direction(angles);
            let desired = pivot - fwd * CHASE_CAM_BACK_DIST;
            let hard_limit = presentation
                .chase_arm_trace
                .filter(|c| c.matches(clipmap, pivot, fwd, CHASE_ARM_CACHE_VIEW_PIVOT_EPS_SQ))
                .map_or_else(|| chase_arm_fraction(clipmap, pivot, fwd), |c| c.fraction);
            let eased = if presentation.chase_arm.is_finite() {
                presentation.chase_arm.clamp(0.0, 1.0)
            } else {
                1.0
            };
            pivot.lerp(desired, hard_limit.min(eased))
        }
    };
    origin.is_finite().then_some(VehicleCameraPose {
        origin,
        angles_deg: angles,
        mode,
    })
}

/// Look up an entity by `number` using `binary_search_by_key` on snapshot-sorted slices, with a
/// linear fallback if a synthetic caller passed an unsorted slice.
#[inline]
fn find_entity_by_num(entities: &[EntityState], number: i32) -> Option<&EntityState> {
    match entities.binary_search_by_key(&number, |e| e.number) {
        Ok(idx) => Some(&entities[idx]),
        Err(_) => entities.iter().find(|e| e.number == number),
    }
}

/// Look up an interpolated entity by `number` using `binary_search_by_key` on snapshot-sorted
/// slices, with a linear fallback if a synthetic caller passed an unsorted slice.
#[inline]
fn find_interpolated_by_num(
    entities: &[InterpolatedEntity],
    number: i32,
) -> Option<&InterpolatedEntity> {
    match entities.binary_search_by_key(&number, |e| e.number) {
        Ok(idx) => Some(&entities[idx]),
        Err(_) => entities.iter().find(|e| e.number == number),
    }
}

/// Render pose of a remote player riding a vehicle (built-in archetypes; see
/// [`seated_crew_pose_with_registry`] for data-driven definitions).
#[must_use]
pub fn seated_crew_pose(
    player: &InterpolatedEntity,
    rendered: &[InterpolatedEntity],
) -> Option<Option<SeatWorldPose>> {
    seated_crew_pose_with_registry(player, rendered, builtin_vehicle_registry())
}

/// Render pose of a remote player riding any registered vehicle: `None` when `player` is not
/// seated, `Some(None)` when their seat is inside an armoured hull (not drawn), otherwise the seat
/// pose on the interpolated vehicle in `rendered` (so crew never jitter against the moving hull).
#[must_use]
pub fn seated_crew_pose_with_registry(
    player: &InterpolatedEntity,
    rendered: &[InterpolatedEntity],
    registry: &VehicleDefRegistry,
) -> Option<Option<SeatWorldPose>> {
    let binding = decode_entity_vehicle_seat(&player.state)?;
    let (def_id, vehicle) = find_interpolated_by_num(rendered, binding.vehicle_entity_num)
        .and_then(|ent| interpolated_vehicle_move_with_registry(ent, registry))?;
    let spec = registry.get_spec(def_id)?;
    let seat = spec.seats.get(usize::from(binding.seat_index))?;
    if !seat.exposed {
        return Some(None);
    }
    Some(vehicle_seat_world_transform_with_spec(
        &vehicle,
        spec,
        binding.seat_index,
    ))
}

/// Resolve a remote seated player's Z-up world [`SeatWorldPose`] from their parent vehicle entity
/// inside `entities` (built-in archetypes; see [`resolve_seated_entity_pose_with_registry`] for
/// data-driven definitions).
#[must_use]
pub fn resolve_seated_entity_pose(
    player_es: &EntityState,
    entities: &[EntityState],
) -> Option<SeatWorldPose> {
    resolve_seated_entity_pose_with_registry(player_es, entities, builtin_vehicle_registry())
}

/// Resolve a remote seated player's Z-up world [`SeatWorldPose`] from their parent vehicle entity
/// inside `entities` using `registry`, avoiding passenger jitter or drift relative to moving
/// hulls.
#[must_use]
pub fn resolve_seated_entity_pose_with_registry(
    player_es: &EntityState,
    entities: &[EntityState],
    registry: &VehicleDefRegistry,
) -> Option<SeatWorldPose> {
    let binding = decode_entity_vehicle_seat(player_es)?;
    let net = find_entity_by_num(entities, binding.vehicle_entity_num)
        .and_then(VehicleNetState::from_entity_state)?;
    let (def_id, state) = net_state_to_vehicle_move_with_registry(&net, registry, 0)?;
    let spec = registry.get_spec(def_id)?;
    vehicle_seat_world_transform_with_spec(&state, spec, binding.seat_index)
}

/// Build the pure-Rust [`VehicleHudState`] view-model for the local player if seated in a built-in
/// vehicle (see [`build_vehicle_hud_with_registry`] for data-driven definitions).
#[must_use]
pub fn build_vehicle_hud(
    ps: &PlayerState,
    entities: &[EntityState],
    server_time_ms: i32,
) -> Option<VehicleHudState> {
    build_vehicle_hud_with_registry(ps, entities, server_time_ms, builtin_vehicle_registry())
}

/// Build the pure-Rust [`VehicleHudState`] view-model for the local player if seated in any
/// vehicle registered in `registry`.
#[must_use]
pub fn build_vehicle_hud_with_registry(
    ps: &PlayerState,
    entities: &[EntityState],
    server_time_ms: i32,
    registry: &VehicleDefRegistry,
) -> Option<VehicleHudState> {
    let binding = decode_player_vehicle_seat(ps)?;
    let net = find_entity_by_num(entities, binding.vehicle_entity_num)
        .and_then(VehicleNetState::from_entity_state)?;
    let def_id = decode_vehicle_def_id(&net)?;
    let spec = registry.get_spec(def_id)?;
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
                label: s.label.clone(),
                role: s.role,
                weapon_slot: s.weapon_slot.clone(),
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
        def_id,
        def_name: spec.name.clone(),
        vehicle_type: fallback_vehicle_type_for_spec(spec),
        team_num: net.team_num,
        display_name: spec.display_name.clone(),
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
        encode_player_vehicle_seat, vehicle_def_id_to_wire_u8,
    };
    use etgold_physics::{IbspCollisionWorld, vehicle_seat_world_transform, vmove};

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
            layer_surface_flags: Vec::new(),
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

        // Seat cameras: first person at the seat eye of the rendered (sprung) hull, chase camera
        // a full arm behind the smoothed pivot on open ground.
        let fp = local_vehicle_view(
            &seated,
            Vec3::ZERO,
            VehicleCameraMode::FirstPerson,
            &clip,
            1330,
            0.0,
        )
        .expect("fp");
        let visual = seated.visual_state(1330, 0.0);
        assert_eq!(
            fp.origin,
            vehicle_seat_world_transform(&visual, 0)
                .expect("pose")
                .eye_origin
        );
        let tp = local_vehicle_view(
            &seated,
            Vec3::ZERO,
            VehicleCameraMode::ThirdPerson,
            &clip,
            1330,
            0.0,
        )
        .expect("tp");
        let (chassis, suspension) = seated.presentation_at(1330, 0.0);
        let pivot = Vec3::new(
            chassis.origin.x,
            chassis.origin.y,
            seated.presentation.chase_pivot_z
                + CHASE_CAM_UP_OFFSET
                + suspension.heave * CHASE_CAM_SUSPENSION_FOLLOW,
        );
        assert!(((pivot - tp.origin).length() - CHASE_CAM_BACK_DIST).abs() < 1.0);

        // Leaving the vehicle drops the seat.
        assert!(
            predictor
                .resolve_local_seat(&PlayerState::default(), &[], &[], &cmds, &clip, 1340)
                .is_none()
        );
    }

    /// `count` 8 ms driver commands after `t = 1000` at throttle `forward_move`.
    fn driver_cmds(count: i32, forward_move: i8) -> Vec<UserCmd> {
        (1..=count)
            .map(|i| UserCmd {
                server_time: 1000 + i * 8,
                forward_move,
                ..Default::default()
            })
            .collect()
    }

    /// A tank that idled for a second at the origin (chassis settled on its suspension),
    /// stepped by the server-side `vmove` up to `t = 1000`.
    fn settled_tank(clip: &ClipMap) -> VehicleMoveState {
        let world = clip.egw_world().expect("egw world");
        let mut state = VehicleMoveState::spawn(VehicleType::Tank, Vec3::ZERO, 0.0, 0);
        for i in 1..=125 {
            let input = VehicleMoveInput {
                server_time: i * 8,
                has_driver: true,
                ..Default::default()
            };
            vmove(&mut state, &input, world, 512, &VmoveConfig::default());
        }
        assert_eq!(state.command_time, 1000);
        state
    }

    #[test]
    fn driver_presentation_blends_command_ticks_and_feeds_the_sprung_body() {
        let clip = flat_egw_clip();
        let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
        occupants[0] = Some(0);
        let start = settled_tank(&clip);
        let cmds = driver_cmds(40, 127);
        let es = tank_net(&start, occupants).to_entity_state(1000, 0);
        let mut predictor = ClientVehiclePredictor::new();
        let last = cmds.last().expect("cmds").server_time;
        let seated = predictor
            .resolve_local_seat(&seated_ps(1000, 0), &[es], &[], &cmds, &clip, last + 4)
            .expect("seated");
        let p = &seated.presentation;
        // The newest tick is the predicted state; the blend source is exactly one tick older.
        assert_eq!(p.to, seated.state);
        assert_eq!(p.to.command_time, last);
        assert_eq!(p.from.command_time, last - 8);
        assert!(p.to.origin.x > p.from.origin.x, "the tank drives forward");
        // Halfway through the tick the hull is drawn halfway between the two ticks.
        let (mid, _) = seated.presentation_at(last + 4, 0.0);
        assert!((mid.origin - (p.from.origin + p.to.origin) * 0.5).length() < 1e-3);
        assert_eq!(seated.presentation_at(last, 0.0).0.origin, p.from.origin);
        assert_eq!(seated.presentation_at(last + 8, 0.0).0.origin, p.to.origin);
        // Full throttle squats the cosmetic body nose-up, never touching the predicted state.
        assert!(p.suspension_to.pitch_deg < -0.2, "{:?}", p.suspension_to);
        assert!(seated.visual_state(last + 8, 0.0).hull_angles.x < seated.state.hull_angles.x);
    }

    #[test]
    fn chase_camera_eases_pivot_pops_and_releases_the_arm_slowly() {
        let clip = flat_egw_clip();
        let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
        occupants[0] = Some(0);
        // Parked (idle commands) so the pivot target holds still between the two frames.
        let start = settled_tank(&clip);
        let cmds = driver_cmds(10, 0);
        let es = tank_net(&start, occupants).to_entity_state(1000, 0);
        let mut predictor = ClientVehiclePredictor::new();
        let last = cmds.last().expect("cmds").server_time;
        let ps = seated_ps(1000, 0);
        let first = predictor
            .resolve_local_seat(&ps, &[es], &[], &cmds, &clip, last)
            .expect("seated");
        let settled_z = first.presentation.chase_pivot_z;
        assert!(
            (first.presentation.chase_arm - 1.0).abs() < 1e-6,
            "open ground"
        );

        // A 16-unit height pop and an obstruction that just cleared: both ease, neither snaps.
        predictor.chase_pivot_z = Some(settled_z - 16.0);
        predictor.chase_arm = Some(0.2);
        let seated = predictor
            .resolve_local_seat(&ps, &[es], &[], &cmds, &clip, last + 8)
            .expect("seated");
        let p = &seated.presentation;
        let (chassis, suspension) = seated.presentation_at(last + 8, 0.0);
        let popped = settled_z - 16.0;
        let moved = p.chase_pivot_z - popped;
        assert!(
            moved > 0.01 && moved < 0.5 * (chassis.origin.z - popped),
            "{moved}"
        );
        assert!(p.chase_arm > 0.2 && p.chase_arm < 0.3, "{}", p.chase_arm);
        let tp = local_vehicle_view(
            &seated,
            Vec3::ZERO,
            VehicleCameraMode::ThirdPerson,
            &clip,
            last + 8,
            0.0,
        )
        .expect("tp");
        let pivot = Vec3::new(
            chassis.origin.x,
            chassis.origin.y,
            p.chase_pivot_z + CHASE_CAM_UP_OFFSET + suspension.heave * CHASE_CAM_SUSPENSION_FOLLOW,
        );
        let arm = (pivot - tp.origin).length();
        assert!(
            (arm - p.chase_arm * CHASE_CAM_BACK_DIST).abs() < 1.0,
            "{arm}"
        );
    }

    #[test]
    fn ground_contact_seed_and_smoothstep_error_decay() {
        let clip = flat_egw_clip();
        let world = clip.egw_world().expect("egw world");
        let tank_spec = DynamicVehicleSpec::from_static(vehicle_spec(VehicleType::Tank));
        let mut resting = VehicleMoveState::spawn(VehicleType::Tank, Vec3::ZERO, 0.0, 0);
        seed_ground_contact_with_spec(&mut resting, &tank_spec, world, 512);
        assert!(resting.grounded);
        assert!(resting.ground_normal.z > 0.99);
        let mut hanging =
            VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(0.0, 0.0, 24.0), 0.0, 0);
        hanging.grounded = true;
        seed_ground_contact_with_spec(&mut hanging, &tank_spec, world, 512);
        assert!(
            !hanging.grounded,
            "a hull 24 units up is falling, as on the server"
        );

        let mut predictor = ClientVehiclePredictor::new();
        predictor.error_offset = Vec3::new(10.0, 0.0, 0.0);
        predictor.last_error_time = 1000;
        assert_eq!(
            predictor.smoothed_error_offset(1000),
            Vec3::new(10.0, 0.0, 0.0)
        );
        // Smoothstep: no velocity kink at the start, half way at half the window, then zero.
        assert!(predictor.smoothed_error_offset(1010).x > 9.5);
        let half = predictor.smoothed_error_offset(1000 + VEHICLE_ERROR_DECAY_MS / 2);
        assert!((half.x - 5.0).abs() < 1e-3);
        assert_eq!(
            predictor.smoothed_error_offset(1000 + VEHICLE_ERROR_DECAY_MS),
            Vec3::ZERO
        );
    }

    #[test]
    fn gunner_rides_the_velocity_smoothed_interpolated_hull() {
        let clip = flat_egw_clip();
        let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
        occupants[0] = Some(3);
        occupants[1] = Some(0);
        let mut predictor = ClientVehiclePredictor::new();
        let ps = seated_ps(1000, 1);
        let mut resolve = |x: f32, time: i32| {
            let mut state = VehicleMoveState::spawn(VehicleType::Tank, Vec3::ZERO, 0.0, 0);
            state.origin.x = x;
            state.velocity = Vec3::new(260.0, 0.0, 0.0);
            let es = tank_net(&state, occupants).to_entity_state(time, 0);
            predictor
                .resolve_local_seat(&ps, &[es], &[interp(es)], &[], &clip, time)
                .expect("seated")
        };
        resolve(0.0, 1000);
        let steady = resolve(2.08, 1008);
        assert!((steady.presentation.to.origin.x - 2.08).abs() < 1e-3);
        // An uneven snapshot step (6.0 instead of 4.16) is bled in, not copied.
        let uneven = resolve(6.0, 1016);
        assert!(!uneven.predicted);
        assert_eq!(uneven.role, SeatRole::Gunner);
        assert_eq!(
            uneven.state.origin.x, 6.0,
            "gameplay state stays authoritative"
        );
        let shown = uneven.presentation.to.origin.x;
        assert!(shown > 4.17 && shown < 5.0, "{shown}");
        assert_eq!(uneven.presentation.from, uneven.presentation.to);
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

    #[test]
    fn driver_prediction_cache_skips_unchanged_cmds_and_invalidates_cleanly() {
        let clip = flat_egw_clip();
        let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
        occupants[0] = Some(0);
        let start = settled_tank(&clip);
        let es = tank_net(&start, occupants).to_entity_state(1000, 0);
        let mut cmds: Vec<UserCmd> = (1..=16)
            .map(|i| UserCmd {
                server_time: 1000 + i * 8,
                forward_move: 127,
                right_move: if i > 6 { 48 } else { 0 },
                ..Default::default()
            })
            .collect();
        let ps = seated_ps(1000, 0);

        let mut predictor = ClientVehiclePredictor::new();
        let first = predictor
            .resolve_local_seat_with_snap_time(
                &ps,
                &[es],
                &[],
                &cmds[..10],
                &clip,
                1080,
                Some(1000),
            )
            .expect("first pass");
        assert_eq!(predictor.last_vmove_steps, 10);

        // Repeated render frame with unchanged snapshot and commands: full cache hit (0 vmove).
        let cached = predictor
            .resolve_local_seat_with_snap_time(
                &ps,
                &[es],
                &[],
                &cmds[..10],
                &clip,
                1084,
                Some(1000),
            )
            .expect("cached pass");
        assert_eq!(predictor.last_vmove_steps, 0);
        assert_eq!(cached.state, first.state);
        assert_eq!(cached.presentation.from, first.presentation.from);

        // Appending 3 new commands replays only those 3 and stays bit-identical to full replay.
        let inc = predictor
            .resolve_local_seat_with_snap_time(
                &ps,
                &[es],
                &[],
                &cmds[..13],
                &clip,
                1104,
                Some(1000),
            )
            .expect("incremental pass");
        assert_eq!(predictor.last_vmove_steps, 3);
        let mut fresh = ClientVehiclePredictor::new();
        let ref_inc = fresh
            .resolve_local_seat_with_snap_time(
                &ps,
                &[es],
                &[],
                &cmds[..13],
                &clip,
                1104,
                Some(1000),
            )
            .expect("fresh incremental");
        assert_eq!(inc.state, ref_inc.state);
        assert_eq!(inc.presentation.from, ref_inc.presentation.from);

        // New snapshot server time invalidates the base key and forces a full replay.
        let resnapped = predictor
            .resolve_local_seat_with_snap_time(
                &ps,
                &[es],
                &[],
                &cmds[..13],
                &clip,
                1108,
                Some(1050),
            )
            .expect("new snapshot");
        assert_eq!(predictor.last_vmove_steps, 13);
        assert_eq!(resnapped.state, ref_inc.state);

        // Modifying command 5 keeps steps 0..5 cached and replays only steps 5..13 (8 commands).
        cmds[5].right_move = -64;
        let diverged = predictor
            .resolve_local_seat_with_snap_time(
                &ps,
                &[es],
                &[],
                &cmds[..13],
                &clip,
                1112,
                Some(1050),
            )
            .expect("diverged");
        assert_eq!(predictor.last_vmove_steps, 8);
        let mut fresh_div = ClientVehiclePredictor::new();
        let ref_div = fresh_div
            .resolve_local_seat_with_snap_time(
                &ps,
                &[es],
                &[],
                &cmds[..13],
                &clip,
                1112,
                Some(1050),
            )
            .expect("fresh diverged");
        assert_eq!(diverged.state, ref_div.state);

        // Switching to a non-driver seat clears the driver replay cache; returning replays all.
        let gunner = predictor
            .resolve_local_seat_with_snap_time(
                &seated_ps(1000, 1),
                &[es],
                &[interp(es)],
                &cmds[..13],
                &clip,
                1116,
                Some(1050),
            )
            .expect("gunner");
        assert!(!gunner.predicted);
        assert_eq!(predictor.last_vmove_steps, 0);
        let back = predictor
            .resolve_local_seat_with_snap_time(
                &ps,
                &[es],
                &[],
                &cmds[..13],
                &clip,
                1120,
                Some(1050),
            )
            .expect("driver again");
        assert_eq!(predictor.last_vmove_steps, 13);
        assert_eq!(back.state, ref_div.state);
    }

    #[test]
    fn chase_arm_trace_is_reused_between_presentation_and_local_view() {
        let clip = flat_egw_clip();
        let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
        occupants[0] = Some(0);
        let start = settled_tank(&clip);
        let cmds = driver_cmds(4, 0);
        let es = tank_net(&start, occupants).to_entity_state(1000, 0);
        let ps = seated_ps(1000, 0);
        let last = cmds.last().expect("cmds").server_time;

        let mut predictor = ClientVehiclePredictor::new();
        let mut seated = predictor
            .resolve_local_seat(&ps, &[es], &[], &cmds, &clip, last)
            .expect("seated");
        let trace = seated
            .presentation
            .chase_arm_trace
            .as_mut()
            .expect("presentation caches chase-arm trace");
        trace.fraction = 0.42;
        seated.presentation.chase_arm = 1.0;

        // Matching pose, angles, and clipmap reuse the cached fraction instead of re-tracing.
        let tp = local_vehicle_view(
            &seated,
            Vec3::ZERO,
            VehicleCameraMode::ThirdPerson,
            &clip,
            last,
            0.0,
        )
        .expect("tp cached");
        let (chassis, suspension) = seated.presentation_at(last, 0.0);
        let pivot = Vec3::new(
            chassis.origin.x,
            chassis.origin.y,
            seated.presentation.chase_pivot_z
                + CHASE_CAM_UP_OFFSET
                + suspension.heave * CHASE_CAM_SUSPENSION_FOLLOW,
        );
        let arm = (pivot - tp.origin).length();
        assert!((arm - 0.42 * CHASE_CAM_BACK_DIST).abs() < 1e-2, "{arm}");

        // Turning the view outside the cache cone misses and traces open ground (`1.0`).
        let rotated = local_vehicle_view(
            &seated,
            Vec3::new(0.0, 30.0, 0.0),
            VehicleCameraMode::ThirdPerson,
            &clip,
            last,
            0.0,
        )
        .expect("tp rotated");
        let arm_rot = (pivot - rotated.origin).length();
        assert!((arm_rot - CHASE_CAM_BACK_DIST).abs() < 1e-2, "{arm_rot}");
    }

    #[test]
    fn sorted_and_unsorted_entity_lookups_find_vehicles() {
        let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
        occupants[0] = Some(3);
        occupants[1] = Some(4);
        let state =
            VehicleMoveState::spawn(VehicleType::Tank, Vec3::new(100.0, 0.0, 10.0), 90.0, 0);
        let tank_es = tank_net(&state, occupants).to_entity_state(1000, 0);
        let filler = |number: i32| EntityState {
            number,
            ..Default::default()
        };
        let mut crew_es = EntityState {
            number: 4,
            e_type: 1,
            ..Default::default()
        };
        encode_entity_vehicle_seat(
            &mut crew_es,
            Some(PlayerVehicleSeat {
                vehicle_entity_num: 512,
                seat_index: 1,
            }),
        );
        let sorted = [filler(10), filler(200), tank_es, filler(800)];
        let unsorted = [filler(800), tank_es, filler(10)];
        let ps = seated_ps(1000, 1);

        for entities in [sorted.as_slice(), unsorted.as_slice()] {
            let hud = build_vehicle_hud(&ps, entities, 1000).expect("hud");
            assert_eq!(hud.vehicle_entity_num, 512);
            let pose = resolve_seated_entity_pose(&crew_es, entities).expect("pose");
            assert!(pose.origin.z > state.origin.z + 60.0);
        }
        let sorted_rendered = [
            interp(filler(10)),
            interp(filler(200)),
            interp(tank_es),
            interp(filler(800)),
        ];
        let pose = seated_crew_pose(&interp(crew_es), &sorted_rendered)
            .flatten()
            .expect("sorted crew pose");
        assert!(pose.origin.z > state.origin.z + 60.0);
    }

    const TEST_JEEP_TOML: &str = r#"
schema_version = 1
name = "willys_jeep"
display_name = "Willys Jeep"
class = "wheeled"

[hull]
mins = [-76.0, -34.0, 0.0]
maxs = [76.0, 34.0, 62.0]
mass_kg = 1150.0
ground_clearance = 14.0
deck_height = 56.0
superstructure_half_length = 0.0

[handling]
max_forward_speed = 520.0
max_reverse_speed = 160.0
acceleration = 360.0
brake_decel = 480.0
rolling_drag = 1.15
lateral_grip = 9.5
turn_rate_deg_per_sec = 92.0
max_steer_angle_deg = 36.0
wheel_radius = 15.0
step_height = 20.0
max_climb_deg = 34.0

[suspension]
probes = [
    [52.0, 26.0],
    [52.0, -26.0],
    [-52.0, 26.0],
    [-52.0, -26.0],
]
sag = 6.0
travel = 10.0
droop = 10.0
damping = 0.4
tilt_rate = 12.0
body_pitch_per_g = 5.0
body_roll_per_g = 4.5

[health]
max_health = 180
default_respawn_ms = 20000

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [6.0, 14.0, 28.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = false
pitch_min_deg = -35.0
pitch_max_deg = 35.0
exit_local_offset = [12.0, 66.0, 0.0]

[[seats]]
label = "Passenger"
role = "passenger"
attach_tag = "tag_seat_pass_1"
local_offset = [6.0, -14.0, 28.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = true
pitch_min_deg = -75.0
pitch_max_deg = 65.0
exit_local_offset = [12.0, -66.0, 0.0]

[[seats]]
label = "Rear MG"
role = "gunner"
attach_tag = "tag_seat_top_mg"
local_offset = [-36.0, 0.0, 38.0]
eye_offset = [0.0, 0.0, 26.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = false
weapon_slot = "top_mg"
pitch_min_deg = -50.0
pitch_max_deg = 20.0
exit_local_offset = [-96.0, 0.0, 0.0]

[weapons.top_mg]
weapon_ref = "browning"
pivot_offset = [-32.0, 0.0, 56.0]
muzzle_tag = "tag_muzzle_top_mg"
fire_interval_ms = 90
damage = 18
heat_per_shot = 10
cool_per_sec = 70.0
slew_deg_per_sec = 210.0

[render]
model_lod0 = "models/vehicles/willys_jeep_lod0.glb"
model_lod1 = "models/vehicles/willys_jeep_lod1.glb"
damaged_model = "models/vehicles/willys_jeep_wreck.glb"
hull_node = "jeep_hull"
top_mg_node = "jeep_pedestal_mg"
wheel_nodes = ["jeep_wheel_fl", "jeep_wheel_fr", "jeep_wheel_rl", "jeep_wheel_rr"]
steerable_wheel_nodes = ["jeep_wheel_fl", "jeep_wheel_fr"]
"#;

    #[test]
    fn custom_jeep_definition_predicts_with_vmove_with_spec_and_populates_hud_and_seats() {
        let mut reg = VehicleDefRegistry::with_builtins();
        let jeep_id = reg
            .register_from_toml(TEST_JEEP_TOML)
            .expect("register jeep");
        assert_eq!(jeep_id, VehicleDefId(2));
        let spec = reg.get_spec(jeep_id).expect("jeep spec").clone();
        let reg_arc = Arc::new(reg);

        let clip = flat_egw_clip();
        let world = clip.egw_world().expect("egw world");
        let cfg = VmoveConfig::default();

        let mut start = VehicleMoveState::spawn(
            fallback_vehicle_type_for_spec(&spec),
            Vec3::new(0.0, 0.0, 14.0),
            0.0,
            1000,
        );
        let cmds: Vec<UserCmd> = (1..=80)
            .map(|i| UserCmd {
                server_time: 1000 + i * 8,
                forward_move: 127,
                right_move: if i > 40 { 48 } else { 0 },
                ..Default::default()
            })
            .collect();
        let mut server = start.clone();
        for cmd in &cmds {
            let input = VehicleMoveInput {
                server_time: cmd.server_time,
                forward_move: cmd.forward_move,
                right_move: cmd.right_move,
                up_move: cmd.up_move,
                driver_aim_angles: Vec3::ZERO,
                has_driver: true,
                top_gunner_aim_angles: None,
            };
            vmove_with_spec(&mut server, &input, &spec, world, 512, &cfg);
        }
        assert!(server.origin.x > 60.0, "jeep drove forward");

        // Encode the jeep with wire vehicle_type_id = 3 (def_id 2 -> modelindex 3).
        let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
        occupants[0] = Some(0);
        occupants[2] = Some(5);
        start.command_time = 1000;
        let jeep_net = VehicleNetState {
            entity_num: 512,
            vehicle_type_id: vehicle_def_id_to_wire_u8(jeep_id.0).expect("wire u8"),
            team_num: 2,
            origin: start.origin,
            velocity: start.velocity,
            hull_angles: start.hull_angles,
            health: 150,
            max_health: 180,
            forward_speed: 200.0,
            seat_count: 3,
            occupants,
            top_mg_heat: 80,
            ..Default::default()
        };
        let jeep_es = jeep_net.to_entity_state(1000, 0);
        assert_eq!(decode_entity_vehicle_def_id(&jeep_es), Some(2));

        let mut predictor = ClientVehiclePredictor::new();
        predictor.set_registry(Arc::clone(&reg_arc));
        let seated = predictor
            .resolve_local_seat(&seated_ps(1000, 0), &[jeep_es], &[], &cmds, &clip, 1640)
            .expect("custom jeep driver seated");
        assert!(seated.predicted);
        assert_eq!(seated.def_id, jeep_id);
        assert_eq!(seated.role, SeatRole::Driver);
        assert_eq!(seated.state.origin, server.origin);
        assert_eq!(seated.state.hull_angles, server.hull_angles);

        // First-person camera uses the custom jeep driver seat offset (`local + eye z = 52`).
        let fp = local_vehicle_view(
            &seated,
            Vec3::ZERO,
            VehicleCameraMode::FirstPerson,
            &clip,
            1640,
            0.0,
        )
        .expect("jeep fp view");
        assert!(fp.origin.is_finite());

        // HUD reflects custom display name, 3 seats, no main cannon, and top MG weapon.
        let hud = build_vehicle_hud_with_registry(&seated_ps(1000, 2), &[jeep_es], 1000, &reg_arc)
            .expect("jeep hud");
        assert_eq!(hud.def_id, jeep_id);
        assert_eq!(hud.def_name, "willys_jeep");
        assert_eq!(hud.display_name, "Willys Jeep");
        assert_eq!(hud.seats.len(), 3);
        assert_eq!(hud.seats[2].label, "Rear MG");
        assert_eq!(hud.seats[2].weapon_slot.as_deref(), Some("top_mg"));
        assert!(!hud.has_main_cannon);
        assert!(hud.has_top_mg);
        assert_eq!(hud.local_seat_role, SeatRole::Gunner);

        // Remote passenger seat pose resolves using the custom spec.
        let mut passenger_es = EntityState {
            number: 5,
            e_type: 1,
            ..Default::default()
        };
        encode_entity_vehicle_seat(
            &mut passenger_es,
            Some(PlayerVehicleSeat {
                vehicle_entity_num: 512,
                seat_index: 1,
            }),
        );
        let pose = resolve_seated_entity_pose_with_registry(&passenger_es, &[jeep_es], &reg_arc)
            .expect("jeep passenger pose");
        assert!((pose.origin.y - (-14.0)).abs() < 1e-3, "{pose:?}");
    }
}
