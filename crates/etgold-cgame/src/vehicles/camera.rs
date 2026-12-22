use etgold_physics::{
    ClipMap, CollisionWorld, DynamicVehicleSpec, MASK_SOLID, SeatRole, VEHICLE_CHASE_CAM_BACK_DIST,
    VEHICLE_CHASE_CAM_TRACE_HALF_EXTENT, VEHICLE_CHASE_CAM_UP_OFFSET, VehicleDefId,
    VehicleMoveState, normalize_deg_360, shortest_deg_delta, vehicle_chase_arm_direction,
    vehicle_seat_world_transform_with_spec,
};
use glam::Vec3;

use super::builtin_vehicle_registry;
use super::motion::{SuspensionOffset, lerp_vehicle_state};
use super::predictor::LocalSeatedVehicle;

/// Distance (Quake units) behind the vehicle in third-person chase camera mode.
pub(super) const CHASE_CAM_BACK_DIST: f32 = VEHICLE_CHASE_CAM_BACK_DIST;

/// Vertical elevation offset (Quake units) above the vehicle origin in third-person chase mode,
/// clearing the original Churchill turret roof and top-mounted MG nest.
pub(super) const CHASE_CAM_UP_OFFSET: f32 = VEHICLE_CHASE_CAM_UP_OFFSET;

/// Smoothing time (s) of the chase-camera pivot height: after riding the hull's vertical
/// velocity, terrain pops / ground snaps are eased in critically damped.
pub const CHASE_PIVOT_SMOOTH_SEC: f32 = 0.16;

/// Pivot height errors beyond this (Quake units) snap the chase camera (respawn / teleport).
pub(super) const CHASE_PIVOT_SNAP_DIST: f32 = 160.0;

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
pub(super) const CHASE_ARM_CACHE_FRAME_PIVOT_EPS_SQ: f32 = 0.01;

/// Minimum cosine similarity between chase look directions for reusing a cached trace
/// (`cos(0.25°) ≈ 0.99999`).
const CHASE_ARM_CACHE_DIR_COS: f32 = 0.999_99;

/// Camera perspective while seated in a Native drivable vehicle.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum VehicleCameraMode {
    /// First-person seat/periscope/gunner optic view at the seat eye anchor.
    #[default]
    FirstPerson,
    /// Third-person chase camera trailing behind the vehicle (clipped against `CollisionWorld`).
    ThirdPerson,
}

impl VehicleCameraMode {
    /// Apply the same cab restriction to direct pose requests and live camera preferences.
    pub(super) fn for_seat(self, spec: &DynamicVehicleSpec, role: SeatRole) -> Self {
        if role.is_driver() && spec.requires_driver_chase_camera() {
            Self::ThirdPerson
        } else {
            self
        }
    }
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

/// Cached result of [`chase_arm_fraction`] so `finish_presentation` and [`local_vehicle_view`]
/// avoid issuing duplicate `ClipMap::box_trace` calls on the same frame/pose.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct CachedChaseArmTrace {
    pub(super) pivot: Vec3,
    pub(super) fwd: Vec3,
    pub(super) clipmap_ptr: usize,
    pub(super) fraction: f32,
}

impl CachedChaseArmTrace {
    #[inline]
    pub(super) fn matches(
        &self,
        clipmap: &ClipMap,
        pivot: Vec3,
        fwd: Vec3,
        pivot_eps_sq: f32,
    ) -> bool {
        self.clipmap_ptr == std::ptr::from_ref(clipmap) as usize
            && self.fraction.is_finite()
            && pivot.is_finite()
            && fwd.is_finite()
            && (pivot - self.pivot).length_squared() <= pivot_eps_sq
            && fwd.dot(self.fwd) >= CHASE_ARM_CACHE_DIR_COS
    }
}

/// Presentation-only pose of the seated vehicle shared by the camera and the hull renderer.
/// Prediction and the server never see it.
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
    pub(super) chase_arm_trace: Option<CachedChaseArmTrace>,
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

/// Unit vector from the chase pivot toward the camera's look direction (orbit pitch clamped
/// so the arm never dives into the ground behind the hull when aiming upward).
pub(super) fn chase_arm_direction(view_angles: Vec3) -> Vec3 {
    vehicle_chase_arm_direction(view_angles)
}

/// Identical pivot for the cached trace and the live camera. A sudden climb can leave
/// the smoothed base below the rendered body even with the usual vertical offset.
pub(super) fn chase_pivot(
    spec: &DynamicVehicleSpec,
    chassis: &VehicleMoveState,
    suspension: SuspensionOffset,
    base_z: f32,
) -> Vec3 {
    let mut pivot = chassis.origin;
    if base_z.is_finite() {
        pivot.z = base_z;
    }
    pivot.z += CHASE_CAM_UP_OFFSET;
    if suspension.heave.is_finite() {
        pivot.z += suspension.heave * CHASE_CAM_SUSPENSION_FOLLOW;
    }
    spec.clear_chase_pivot(&suspension.apply_for_spec(chassis, spec), pivot)
}

/// Unobstructed fraction (`0..=1`) of the chase arm from `pivot` back along `-fwd`.
pub(super) fn chase_arm_fraction(clipmap: &ClipMap, pivot: Vec3, fwd: Vec3) -> f32 {
    if !pivot.is_finite() {
        return 0.0;
    }
    let desired = pivot - fwd * CHASE_CAM_BACK_DIST;
    let half = Vec3::splat(VEHICLE_CHASE_CAM_TRACE_HALF_EXTENT);
    let tr = clipmap.box_trace(pivot, desired, -half, half, 0, MASK_SOLID);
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
    let mode = mode.for_seat(spec, seat.role);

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
            origin: vehicle_seat_world_transform_with_spec(vehicle, spec, seat_index)?.eye_origin,
            angles_deg: aim_angles,
            mode,
        }),
        VehicleCameraMode::ThirdPerson => {
            let fwd = chase_arm_direction(aim_angles);
            let pivot =
                spec.clear_chase_pivot(vehicle, vehicle.origin + Vec3::Z * CHASE_CAM_UP_OFFSET);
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

/// Clamp seat view angles to the seat's pitch and hull-relative yaw limits for `mode`.
pub(super) fn clamp_seat_view_angles(
    spec: &DynamicVehicleSpec,
    chassis: &VehicleMoveState,
    latest_hull_yaw: f32,
    seat_index: u8,
    view_angles_deg: Vec3,
    mode: VehicleCameraMode,
) -> Vec3 {
    let mut angles = Vec3::new(view_angles_deg.x, view_angles_deg.y, 0.0);
    let Some(seat) = spec.seats.get(usize::from(seat_index)) else {
        return angles;
    };
    // Driver commands already include the latest hull turn. Sample just that
    // part at the rendered hull time, leaving mouse look fully responsive.
    if seat.role == SeatRole::Driver {
        angles.y += shortest_deg_delta(latest_hull_yaw, chassis.hull_angles.y);
    }
    let (pitch_min, pitch_max) = match mode {
        VehicleCameraMode::FirstPerson => (seat.pitch_min_deg, seat.pitch_max_deg),
        // Tank main cannon (`DriverGunner`) stays within the gun's elevation/depression limits so
        // the crosshair never dips below what the turret can aim at; other chase seats allow
        // looking slightly further into terrain valleys.
        VehicleCameraMode::ThirdPerson => {
            if seat.role == SeatRole::DriverGunner {
                (seat.pitch_min_deg, seat.pitch_max_deg)
            } else {
                (seat.pitch_min_deg.min(-25.0), seat.pitch_max_deg.max(24.0))
            }
        }
    };
    angles.x = angles.x.clamp(pitch_min, pitch_max);
    if let Some((yaw_min, yaw_max)) = seat.yaw_min_deg.zip(seat.yaw_max_deg) {
        let base_yaw = spec.seat_yaw_reference_deg(chassis, seat_index);
        let rel = shortest_deg_delta(base_yaw, angles.y).clamp(yaw_min, yaw_max);
        angles.y = normalize_deg_360(base_yaw + rel);
    }
    angles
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
    let mode = mode.for_seat(&seated.spec, seat.role);
    let (chassis, suspension) = seated.presentation_at(time_ms, sub_ms);
    let angles = clamp_seat_view_angles(
        &seated.spec,
        &chassis,
        seated.presentation.to.hull_angles.y,
        seated.seat_index,
        view_angles_deg,
        mode,
    );
    let origin = match mode {
        VehicleCameraMode::FirstPerson => {
            let body = suspension.apply_for_spec(&chassis, &seated.spec);
            vehicle_seat_world_transform_with_spec(&body, &seated.spec, seated.seat_index)?
                .eye_origin
        }
        VehicleCameraMode::ThirdPerson => {
            let presentation = &seated.presentation;
            let pivot = chase_pivot(
                &seated.spec,
                &chassis,
                suspension,
                presentation.chase_pivot_z,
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
