use std::sync::Arc;

use etgold_net::{
    EntityState, PlayerState, UserCmd, VehicleNetState, decode_entity_vehicle_def_id,
    decode_player_vehicle_seat, short2angle,
};
use etgold_physics::{
    CONTENTS_BODY, ClipMap, CompositeWorld, DynamicEntityCollider, DynamicVehicleSpec, SeatRole,
    SeatWorldPose, VehicleDefId, VehicleDefRegistry, VehicleMoveState, VehicleType, VmoveConfig,
    normalize_deg_360, shortest_deg_delta, vehicle_seat_world_transform_with_spec,
};
use glam::Vec3;

use super::super::camera::{
    CHASE_ARM_CACHE_FRAME_PIVOT_EPS_SQ, CHASE_ARM_IN_SEC, CHASE_ARM_OUT_SEC,
    CHASE_CAM_SUSPENSION_FOLLOW, CHASE_CAM_UP_OFFSET, CHASE_PIVOT_SMOOTH_SEC,
    CHASE_PIVOT_SNAP_DIST, CachedChaseArmTrace, VehicleCameraMode, VehiclePresentation,
    chase_arm_direction, chase_arm_fraction, clamp_seat_view_angles,
};
use super::super::motion::{SuspensionOffset, exp_blend, smooth_damp, suspension_tuning_for_spec};
use super::super::{decode_vehicle_def_id, fallback_vehicle_type_for_spec};
use super::ClientVehiclePredictor;
use crate::interp::{InterpolatedEntity, find_entity_by_num, find_interpolated_by_num};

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

impl ClientVehiclePredictor {
    /// Resolve the local player's seated vehicle for this frame (`None` when on foot).
    ///
    /// Drivers replay `unacked_cmds` through [`etgold_physics::vmove_with_spec`] against the
    /// client's ETGold World collision (the exact model the Native server steps); gunners and
    /// passengers ride the interpolated vehicle so their view and the rendered hull never drift
    /// apart.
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
