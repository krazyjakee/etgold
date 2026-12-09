use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use etgold_net::{
    EntityState, NATIVE_MAX_CLIENTS, VehicleNetState, WIRE_MAX_VEHICLE_SEATS,
    encode_entity_vehicle_def_id, vehicle_def_id_to_wire_u8,
};
use etgold_physics::{
    CONTENTS_SOLID, CONTENTS_WATER, CollisionWorld, DynamicVehicleSpec, ENTITYNUM_NONE,
    LinkedEntity, MASK_PLAYERSOLID, MASK_SOLID, OrientedBox, STAND_MAXS, STAND_MINS, SeatRole,
    VehicleDefId, VehicleMoveState, approach_angle_deg, normalize_deg_360, shortest_deg_delta,
    vehicle_roof_exit_origin_with_spec, vehicle_seat_world_transform_with_spec, vehicle_spec,
    vehicle_world_bounds_with_spec,
};
use glam::Vec3;

use super::defs::LoadedVehicleDefs;
use super::spawns::VehicleSpawnDef;
use crate::interest::EntityTeam;
use crate::timing::MAX_ANTILAG_REWIND_MS;

/// First entity slot reserved for Native drivable vehicles (leaves `0..128` for clients and
/// `128..512` for map triggers/inline models).
pub const VEHICLE_ENTITY_BASE: i32 = 512;

/// Distance (Quake units) from a vehicle hull centre within which `+activate` boards it.
/// Boarding is also measured from the oriented hull surface ([`VEHICLE_ENTER_REACH`]).
pub const VEHICLE_ENTER_RADIUS: f32 = 220.0;

/// Reach (Quake units) from a player's origin to the closest point of a vehicle's oriented hull
/// within which `+activate` boards it.
pub const VEHICLE_ENTER_REACH: f32 = 96.0;

/// Legacy centre-distance repair radius (Quake units); see [`VEHICLE_REPAIR_REACH`].
pub const VEHICLE_REPAIR_RADIUS: f32 = 180.0;

/// Reach (Quake units) from an engineer's origin to the closest point of a damaged vehicle's
/// oriented hull within which the pliers repair it.
pub const VEHICLE_REPAIR_REACH: f32 = 80.0;

/// Engineer wrench repair rate in hull HP per second.
pub const VEHICLE_REPAIR_HP_PER_SEC: f32 = 40.0;

/// Maximum trace range (Quake units) for Tank main cannon, top MG, and passenger personal weapons.
pub const VEHICLE_WEAPON_MAX_RANGE: f32 = 24_000.0;

/// Maximum entries retained in each vehicle's antilag rewind ring (~500 ms at 20 Hz + margin).
const MAX_ANTILAG_SAMPLES: usize = 32;

/// Kind of vehicle audio event emitted by the simulation for spatial/LOS sound routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VehicleSoundKind {
    Engine,
    MainCannonFire,
    TopMgFire,
    Explosion,
    Repair,
}

/// Vehicle sound cue emitted on a tick, supporting coarse out-of-sight quantization.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleSoundEvent {
    pub vehicle_entity_num: i32,
    pub kind: VehicleSoundKind,
    pub origin: Vec3,
    pub server_time_ms: i32,
}

/// Historical vehicle & exposed-occupant pose sample for lag-compensated hit rewinding.
#[derive(Debug, Clone, Copy)]
pub struct VehicleAntilagSample {
    pub server_time_ms: i32,
    pub hull_origin: Vec3,
    pub hull_bounds: (Vec3, Vec3),
    pub exposed_occupants: [(i32, u8, Vec3); WIRE_MAX_VEHICLE_SEATS],
    pub exposed_occupant_count: u8,
}

impl VehicleAntilagSample {
    /// Borrow the active exposed occupant entries `(client_num, seat_index, world_origin)`.
    #[must_use]
    pub fn exposed_occupants_slice(&self) -> &[(i32, u8, Vec3)] {
        let count = usize::from(self.exposed_occupant_count).min(WIRE_MAX_VEHICLE_SEATS);
        &self.exposed_occupants[..count]
    }
}

/// Per-slot runtime firing state for data-driven vehicle weapons (cooldowns, bursts, clips, heat).
#[derive(Debug, Clone)]
pub struct VehicleWeaponSlotState {
    pub slot: String,
    pub next_fire_time: i32,
    pub clip_remaining: u16,
    pub heat: f32,
    pub overheated: bool,
    pub burst_remaining: u8,
    pub burst_next_time: i32,
    pub burst_shooter: i32,
    pub burst_seat_index: u8,
    pub burst_aim_angles: Vec3,
    pub shot_counter: u32,
}

impl VehicleWeaponSlotState {
    #[must_use]
    pub fn new(slot: String, clip_size: u16, level_time: i32) -> Self {
        Self {
            slot,
            next_fire_time: level_time,
            clip_remaining: clip_size,
            heat: 0.0,
            overheated: false,
            burst_remaining: 0,
            burst_next_time: level_time,
            burst_shooter: ENTITYNUM_NONE,
            burst_seat_index: 0,
            burst_aim_angles: Vec3::ZERO,
            shot_counter: 0,
        }
    }
}

fn initial_custom_weapon_states(
    spec: &DynamicVehicleSpec,
    level_time: i32,
) -> Vec<VehicleWeaponSlotState> {
    spec.custom_weapons
        .iter()
        .map(|w| VehicleWeaponSlotState::new(w.slot.clone(), w.clip_size, level_time))
        .collect()
}

/// Live server-side state for one drivable vehicle instance.
#[derive(Debug, Clone)]
pub struct ServerVehicle {
    pub entity_num: i32,
    /// Stable data-driven vehicle definition ID (`0 = tank`, `1 = transport_truck`, `2+ = custom`).
    pub def_id: VehicleDefId,
    /// Authoritative runtime specification loaded from [`etgold_physics::VehicleDefRegistry`].
    pub spec: Arc<DynamicVehicleSpec>,
    pub spawn: VehicleSpawnDef,
    pub team: EntityTeam,
    pub move_state: VehicleMoveState,
    pub health: i32,
    pub occupants: [Option<i32>; WIRE_MAX_VEHICLE_SEATS],
    pub cannon_ready_time: i32,
    pub top_mg_next_fire_time: i32,
    pub top_mg_heat: f32,
    pub top_mg_overheated: bool,
    /// Networked `VEHICLE_FLAG_CANNON_FIRING` for this frame's snapshot (published from
    /// [`Self::cannon_fire_pending`] at the start of `run_frame`).
    pub cannon_fired_this_tick: bool,
    /// Networked `VEHICLE_FLAG_MG_FIRING` for this frame's snapshot (published from
    /// [`Self::mg_fire_pending`] at the start of `run_frame`).
    pub mg_fired_this_tick: bool,
    /// Cannon fired during client think since the last `run_frame`. Client think runs before
    /// `run_frame` in a server tick, so firing must not write the per-frame flag directly or
    /// `run_frame`'s reset would wipe it before the snapshot is built.
    pub cannon_fire_pending: bool,
    /// Top MG fired during client think since the last `run_frame` (see
    /// [`Self::cannon_fire_pending`]).
    pub mg_fire_pending: bool,
    /// Earliest server time (ms) the horn may sound again (#180).
    pub horn_ready_time: i32,
    /// Server time (ms) until which the networked `VEHICLE_FLAG_HORN` stays up (#180).
    pub horn_until_ms: i32,
    pub respawn_at_ms: i32,
    pub repair_remainder: f32,
    pub antilag_history: VecDeque<VehicleAntilagSample>,
    /// Client slot whose command clock last drove `move_state.command_time` (`None` if empty).
    pub(in crate::vehicles) last_driver: Option<i32>,
    /// `true` while a gated pad (`team "owner"`, `region_id`, `objective_id`) holds no vehicle:
    /// the slot is unlinked, absent from snapshots and treated as destroyed.
    pub dormant: bool,
    /// Last region owner seen by the pad sync for `team "owner"` pads (`None` until known).
    pub(in crate::vehicles) pad_owner: Option<EntityTeam>,
    /// Server time of the last frame with any occupant (orphaned-vehicle abandonment).
    pub(in crate::vehicles) last_occupied_ms: i32,
    /// Per-slot runtime state for custom / extended vehicle weapons (#203).
    pub custom_weapon_states: Vec<VehicleWeaponSlotState>,
    /// Active custom-gravity projectiles `(ordnance_entity_num, gravity_scale)` launched by this
    /// vehicle whose `gravity_scale` is neither `0.0` nor `1.0` (#203).
    pub(in crate::vehicles) custom_projectile_gravity: Vec<(i32, f32)>,
    /// Last server time (ms) at which custom weapon heat/bursts were ticked.
    pub(in crate::vehicles) last_custom_weapon_tick_ms: i32,
}

impl ServerVehicle {
    /// Spawn an intact [`ServerVehicle`] from a built-in `spawn` at `level_time`.
    #[must_use]
    pub fn from_spawn(entity_num: i32, spawn: VehicleSpawnDef, level_time: i32) -> Self {
        let builtins = LoadedVehicleDefs::with_builtins();
        let fallback_id = VehicleDefId::from_vehicle_type(spawn.vehicle_type);
        let spec = builtins
            .spec_arc(spawn.def_id)
            .or_else(|| builtins.spec_arc(fallback_id))
            .unwrap_or_else(|| {
                Arc::new(DynamicVehicleSpec::from_static(vehicle_spec(
                    spawn.vehicle_type,
                )))
            });
        Self::from_spawn_with_spec(entity_num, spawn, spec, level_time)
    }

    /// Spawn an intact [`ServerVehicle`] from `spawn` and its resolved [`DynamicVehicleSpec`].
    #[must_use]
    pub fn from_spawn_with_spec(
        entity_num: i32,
        spawn: VehicleSpawnDef,
        spec: Arc<DynamicVehicleSpec>,
        level_time: i32,
    ) -> Self {
        let def_id = spawn.def_id;
        let max_health = spec.max_health;
        let custom_weapon_states = initial_custom_weapon_states(&spec, level_time);
        Self {
            entity_num,
            def_id,
            spec,
            team: spawn.team,
            move_state: VehicleMoveState::spawn(
                spawn.vehicle_type,
                spawn.origin,
                spawn.yaw_deg,
                level_time,
            ),
            health: max_health,
            occupants: [None; WIRE_MAX_VEHICLE_SEATS],
            cannon_ready_time: level_time,
            top_mg_next_fire_time: level_time,
            top_mg_heat: 0.0,
            top_mg_overheated: false,
            cannon_fired_this_tick: false,
            mg_fired_this_tick: false,
            cannon_fire_pending: false,
            mg_fire_pending: false,
            horn_ready_time: level_time,
            horn_until_ms: 0,
            respawn_at_ms: 0,
            repair_remainder: 0.0,
            antilag_history: VecDeque::with_capacity(MAX_ANTILAG_SAMPLES),
            last_driver: None,
            dormant: false,
            pad_owner: None,
            last_occupied_ms: level_time,
            custom_weapon_states,
            custom_projectile_gravity: Vec::new(),
            last_custom_weapon_tick_ms: level_time,
            spawn,
        }
    }

    /// `true` when the vehicle exists in the world (intact or wreck), i.e. not a dormant pad.
    #[must_use]
    pub const fn is_present(&self) -> bool {
        !self.dormant
    }

    /// Remove the vehicle from the world, leaving its pad dormant until `respawn_at_ms`. The
    /// caller unlinks the entity. Occupants must already have been ejected.
    pub(in crate::vehicles) fn make_dormant(&mut self, respawn_at_ms: i32) {
        self.dormant = true;
        self.health = 0;
        self.move_state.destroyed = true;
        self.move_state.velocity = Vec3::ZERO;
        self.occupants = [None; WIRE_MAX_VEHICLE_SEATS];
        self.last_driver = None;
        self.respawn_at_ms = respawn_at_ms.max(1);
        self.antilag_history.clear();
        for slot in &mut self.custom_weapon_states {
            slot.burst_remaining = 0;
            slot.heat = 0.0;
            slot.overheated = false;
        }
        self.custom_projectile_gravity.clear();
    }

    #[must_use]
    pub fn seat_count(&self) -> usize {
        self.spec.seats.len()
    }

    #[must_use]
    pub fn has_any_occupant(&self) -> bool {
        let count = self.seat_count().min(WIRE_MAX_VEHICLE_SEATS);
        self.occupants[..count].iter().any(Option::is_some)
    }

    /// Returns `true` when any dedicated `SeatRole::Gunner` seat is currently occupied.
    #[must_use]
    pub(in crate::vehicles) fn has_occupied_gunner_seat(&self) -> bool {
        self.spec.seats.iter().enumerate().any(|(idx, seat)| {
            seat.role == SeatRole::Gunner && self.occupants.get(idx).copied().flatten().is_some()
        })
    }

    /// Returns `true` when stationary, grounded, driverless, and settled so `run_frame` can skip
    /// `vmove` and `link_entity`.
    #[must_use]
    pub(in crate::vehicles) fn can_sleep(&self) -> bool {
        if self.occupants[0].is_some() || !self.move_state.grounded {
            return false;
        }
        if self.move_state.velocity.length_squared() >= 1.0 {
            return false;
        }
        if !self.spec.tracked && self.move_state.steer_angle_deg.abs() >= 0.1 {
            return false;
        }
        let has_top_gunner = self.has_occupied_gunner_seat();
        let mg_base_yaw = if self.spec.top_mg_attached_to_turret() {
            self.move_state.turret_yaw
        } else {
            self.move_state.hull_angles.y
        };
        !(!has_top_gunner
            && self.spec.top_mg_damage > 0
            && (shortest_deg_delta(self.move_state.top_mg_yaw, mg_base_yaw).abs() >= 0.1
                || self.move_state.top_mg_pitch.abs() >= 0.1))
    }

    #[must_use]
    pub const fn is_destroyed(&self) -> bool {
        self.move_state.destroyed || self.health <= 0
    }

    #[must_use]
    pub fn first_free_seat(&self) -> Option<u8> {
        let count = self.seat_count().min(WIRE_MAX_VEHICLE_SEATS);
        (0..count)
            .find(|&i| self.occupants[i].is_none())
            .map(|i| i as u8)
    }

    /// Team of the vehicle's current occupants, if any non-neutral crew is aboard.
    #[must_use]
    pub fn occupant_team(
        &self,
        mut team_of: impl FnMut(i32) -> Option<EntityTeam>,
    ) -> Option<EntityTeam> {
        self.occupants
            .iter()
            .take(self.seat_count())
            .flatten()
            .filter_map(|&cid| team_of(cid))
            .find(|&t| t != EntityTeam::Neutral)
    }

    /// Whether a player on `team` may board this vehicle given its current active crew's team.
    ///
    /// Any team may board an intact unoccupied vehicle (including commandeering an enemy vehicle);
    /// once occupied, only teammates of the active crew may join remaining seats.
    #[must_use]
    pub fn can_team_enter_with_crew(
        &self,
        team: EntityTeam,
        crew_team: Option<EntityTeam>,
    ) -> bool {
        if self.is_destroyed() {
            return false;
        }
        if let Some(crew) = crew_team
            && crew != EntityTeam::Neutral
            && team != EntityTeam::Neutral
            && crew != team
        {
            return false;
        }
        true
    }

    /// Whether an unoccupied intact vehicle may be boarded by `team`.
    ///
    /// Callers with player state should prefer [`Self::can_team_enter_with_crew`] so occupied
    /// vehicles reject opposing-team boarders.
    #[must_use]
    pub fn can_team_enter(&self, team: EntityTeam) -> bool {
        self.can_team_enter_with_crew(team, None)
    }

    /// Effective team of the vehicle: the active crew's team while occupied (so a commandeered
    /// enemy vehicle fights, spots, and registers as its crew's team), otherwise the spawn team.
    #[must_use]
    pub fn effective_team(&self, player_teams: &HashMap<i32, EntityTeam>) -> EntityTeam {
        self.occupant_team(|cid| player_teams.get(&cid).copied())
            .unwrap_or(self.team)
    }

    /// Client numbers of currently exposed occupants (mounted gunners, open passengers).
    #[must_use]
    pub fn exposed_occupants(&self) -> Vec<i32> {
        let mut out = Vec::new();
        for (idx, seat) in self.spec.seats.iter().enumerate() {
            if seat.exposed
                && let Some(client_num) = self.occupants.get(idx).copied().flatten()
            {
                out.push(client_num);
            }
        }
        out
    }

    /// Record the current hull and exposed-occupant positions into the antilag rewind ring.
    pub fn record_antilag_sample(&mut self, server_time_ms: i32) {
        let mut exposed = [(ENTITYNUM_NONE, 0u8, Vec3::ZERO); WIRE_MAX_VEHICLE_SEATS];
        let mut count = 0usize;
        for (idx, seat) in self.spec.seats.iter().enumerate() {
            if seat.exposed
                && count < WIRE_MAX_VEHICLE_SEATS
                && let Some(client_num) = self.occupants.get(idx).copied().flatten()
                && let Some(pose) =
                    vehicle_seat_world_transform_with_spec(&self.move_state, &self.spec, idx as u8)
            {
                exposed[count] = (client_num, idx as u8, pose.origin);
                count += 1;
            }
        }
        if self.antilag_history.len() >= MAX_ANTILAG_SAMPLES {
            self.antilag_history.pop_front();
        }
        self.antilag_history.push_back(VehicleAntilagSample {
            server_time_ms,
            hull_origin: self.move_state.origin,
            hull_bounds: vehicle_world_bounds_with_spec(&self.move_state, &self.spec),
            exposed_occupants: exposed,
            exposed_occupant_count: count as u8,
        });
    }

    /// Look up the closest historical sample at `target_time_ms` (clamped by
    /// [`MAX_ANTILAG_REWIND_MS`]).
    #[must_use]
    pub fn sample_antilag_at(
        &self,
        now_ms: i32,
        target_time_ms: i32,
    ) -> Option<&VehicleAntilagSample> {
        let min_allowed = now_ms.saturating_sub(MAX_ANTILAG_REWIND_MS);
        let clamped_time = target_time_ms.clamp(min_allowed, now_ms);
        self.antilag_history
            .iter()
            .min_by_key(|s| (s.server_time_ms - clamped_time).abs())
    }

    #[must_use]
    pub fn to_net_state(&self, level_time: i32) -> VehicleNetState {
        let spec = &self.spec;
        let mut occ_bytes = [None; WIRE_MAX_VEHICLE_SEATS];
        for (idx, slot) in self.occupants.iter().enumerate().take(spec.seats.len()) {
            if let Some(c) = slot
                && *c >= 0
                && (*c as usize) < NATIVE_MAX_CLIENTS
            {
                occ_bytes[idx] = Some(*c as u8);
            }
        }

        let cannon_reload_byte =
            if spec.main_cannon_reload_ms <= 0 || level_time >= self.cannon_ready_time {
                255
            } else {
                let remaining = (self.cannon_ready_time - level_time).max(0) as f32;
                let frac = 1.0 - (remaining / (spec.main_cannon_reload_ms as f32)).clamp(0.0, 1.0);
                (frac * 255.0).round().clamp(0.0, 255.0) as u8
            };

        let wire_type_id = vehicle_def_id_to_wire_u8(self.def_id.0)
            .unwrap_or_else(|| self.move_state.vehicle_type.to_wire_u8());

        VehicleNetState {
            entity_num: self.entity_num,
            vehicle_type_id: wire_type_id,
            team_num: i32::from(self.team.wire_id()),
            origin: self.move_state.origin,
            velocity: self.move_state.velocity,
            hull_angles: self.move_state.hull_angles,
            turret_pitch: self.move_state.turret_pitch,
            turret_yaw: self.move_state.turret_yaw,
            steer_angle_deg: self.move_state.steer_angle_deg,
            top_mg_pitch: self.move_state.top_mg_pitch,
            top_mg_yaw: self.move_state.top_mg_yaw,
            wheel_spin_deg: self.move_state.wheel_spin_deg,
            health: self.health.clamp(0, spec.max_health),
            max_health: spec.max_health,
            forward_speed: self.move_state.forward_speed(),
            seat_count: spec.seats.len() as u8,
            occupants: occ_bytes,
            cannon_reload_byte,
            top_mg_heat: self.top_mg_heat.round().clamp(0.0, 255.0) as u8,
            cannon_ready_time: self.cannon_ready_time,
            respawn_time: self.respawn_at_ms,
            destroyed: self.is_destroyed(),
            mg_overheated: self.top_mg_overheated,
            cannon_firing: self.cannon_fired_this_tick,
            mg_firing: self.mg_fired_this_tick,
        }
    }

    #[must_use]
    pub fn to_entity_state(&self, level_time: i32) -> EntityState {
        let solid = encode_box_solid(self.spec.hull_mins, self.spec.hull_maxs);
        let mut es = self
            .to_net_state(level_time)
            .to_entity_state(level_time, solid);
        let _ = encode_entity_vehicle_def_id(&mut es, self.def_id.0);
        etgold_net::vehicle::encode_entity_vehicle_horn(
            &mut es,
            !self.is_destroyed() && level_time < self.horn_until_ms,
        );
        es
    }

    /// Build a [`LinkedEntity`] oriented-box collider representing this vehicle hull in
    /// [`CollisionWorld`].
    #[must_use]
    pub fn to_linked_entity(&self) -> LinkedEntity {
        let (abs_mins, abs_maxs) = vehicle_world_bounds_with_spec(&self.move_state, &self.spec);
        let mut linked = LinkedEntity {
            entity_num: self.entity_num,
            origin: self.move_state.origin,
            angles_deg: self.move_state.hull_angles,
            mins: self.spec.hull_mins,
            maxs: self.spec.hull_maxs,
            // `SV_LinkEntity` pads `absmin` / `absmax` by one unit for epsilon-clipped traces.
            abs_mins: abs_mins - Vec3::ONE,
            abs_maxs: abs_maxs + Vec3::ONE,
            contents: CONTENTS_SOLID,
            inline_model: None,
            owner_num: ENTITYNUM_NONE,
            linked: true,
        };
        etgold_physics::mark_oriented_hull_entity(&mut linked);
        linked
    }

    pub fn respawn(&mut self, level_time: i32) {
        self.team = self.spawn.team;
        self.move_state = VehicleMoveState::spawn(
            self.spawn.vehicle_type,
            self.spawn.origin,
            self.spawn.yaw_deg,
            level_time,
        );
        self.health = self.spec.max_health;
        self.occupants = [None; WIRE_MAX_VEHICLE_SEATS];
        self.cannon_ready_time = level_time;
        self.top_mg_next_fire_time = level_time;
        self.top_mg_heat = 0.0;
        self.top_mg_overheated = false;
        self.cannon_fired_this_tick = false;
        self.mg_fired_this_tick = false;
        self.cannon_fire_pending = false;
        self.mg_fire_pending = false;
        self.horn_ready_time = level_time;
        self.horn_until_ms = 0;
        self.respawn_at_ms = 0;
        self.repair_remainder = 0.0;
        self.antilag_history.clear();
        self.last_driver = None;
        self.dormant = false;
        self.last_occupied_ms = level_time;
        self.custom_weapon_states = initial_custom_weapon_states(&self.spec, level_time);
        self.custom_projectile_gravity.clear();
        self.last_custom_weapon_tick_ms = level_time;
    }

    /// [`Self::respawn`] as `team` (the pad's current owner for `team "owner"` pads).
    pub fn respawn_as(&mut self, level_time: i32, team: EntityTeam) {
        self.respawn(level_time);
        self.team = team;
    }
}

/// Pack `(mins, maxs)` into `entityState_t.solid` (`SV_LinkEntity` layout).
///
/// Uses the inscribed half-width (smallest X/Y extent) so clients rebuild the exact oriented hull
/// from `ET_VEHICLE` + `modelindex` without an invisible square wall around long hulls.
pub(in crate::vehicles) fn encode_box_solid(mins: Vec3, maxs: Vec3) -> i32 {
    let half_x = mins.x.abs().min(maxs.x.abs());
    let half_y = mins.y.abs().min(maxs.y.abs());
    let x = (half_x.min(half_y) as i32).clamp(1, 255);
    let zd = ((-mins.z) as i32).clamp(1, 255);
    let zu = ((maxs.z + 32.0) as i32).clamp(1, 255);
    (zu << 16) | (zd << 8) | x
}

#[inline]
pub(in crate::vehicles) fn aabb_overlaps(
    a_mins: Vec3,
    a_maxs: Vec3,
    b_mins: Vec3,
    b_maxs: Vec3,
) -> bool {
    a_mins.x <= b_maxs.x
        && a_maxs.x >= b_mins.x
        && a_mins.y <= b_maxs.y
        && a_maxs.y >= b_mins.y
        && a_mins.z <= b_maxs.z
        && a_maxs.z >= b_mins.z
}

/// Ray-AABB slab intersection returning entry distance along `origin + dir * t` in `[0, max_dist]`.
pub(in crate::vehicles) fn ray_aabb_distance(
    origin: Vec3,
    dir: Vec3,
    mins: Vec3,
    maxs: Vec3,
    max_dist: f32,
) -> Option<f32> {
    let mut tmin = 0.0_f32;
    let mut tmax = max_dist;
    for axis in 0..3 {
        let o = origin[axis];
        let d = dir[axis];
        let bmin = mins[axis];
        let bmax = maxs[axis];
        if d.abs() < 1e-6 {
            if o < bmin || o > bmax {
                return None;
            }
        } else {
            let inv_d = 1.0 / d;
            let mut t1 = (bmin - o) * inv_d;
            let mut t2 = (bmax - o) * inv_d;
            if t1 > t2 {
                std::mem::swap(&mut t1, &mut t2);
            }
            tmin = tmin.max(t1);
            tmax = tmax.min(t2);
            if tmin > tmax {
                return None;
            }
        }
    }
    Some(tmin)
}

/// Closest point to `point` on `vehicle`'s oriented hull (`point` itself when inside).
pub(in crate::vehicles) fn hull_closest_point(
    vehicle: &ServerVehicle,
    point: Vec3,
) -> Option<Vec3> {
    if !point.is_finite() {
        return None;
    }
    let obb = OrientedBox::new(
        vehicle.move_state.origin,
        vehicle.move_state.hull_angles,
        vehicle.spec.hull_mins,
        vehicle.spec.hull_maxs,
    )?;
    let rel = point - obb.center;
    let mut closest = obb.center;
    for (axis, half) in obb.axes.iter().zip(obb.half_extents.to_array()) {
        closest += *axis * rel.dot(*axis).clamp(-half, half);
    }
    closest.is_finite().then_some(closest)
}

/// Line of sight from `eye` to `surface` of `vehicle_ent`, stopping 2 units short so the hull
/// itself never blocks it.
pub(in crate::vehicles) fn hull_point_visible(
    world: &dyn CollisionWorld,
    eye: Vec3,
    surface: Vec3,
    vehicle_ent: i32,
) -> bool {
    let toward_eye = (eye - surface).normalize_or_zero();
    let tr = world.trace_world_and_entities(
        eye,
        surface + toward_eye * 2.0,
        Vec3::ZERO,
        Vec3::ZERO,
        vehicle_ent,
        MASK_SOLID,
        false,
    );
    !tr.start_solid && !tr.all_solid && tr.fraction >= 1.0
}

fn slew_relative_yaw_deg(
    base_yaw: f32,
    current_yaw: f32,
    target_yaw: f32,
    max_slew: f32,
    yaw_min: Option<f32>,
    yaw_max: Option<f32>,
) -> f32 {
    if yaw_min.is_none() && yaw_max.is_none() {
        return approach_angle_deg(current_yaw, target_yaw, max_slew);
    }
    let min = yaw_min.unwrap_or(-180.0);
    let max = yaw_max.unwrap_or(180.0);
    let cur_rel = shortest_deg_delta(base_yaw, current_yaw).clamp(min, max);
    let tgt_rel = shortest_deg_delta(base_yaw, target_yaw).clamp(min, max);
    let step = (tgt_rel - cur_rel).clamp(-max_slew.abs(), max_slew.abs());
    normalize_deg_360(base_yaw + (cur_rel + step).clamp(min, max))
}

/// Independently slew a vehicle's mounted top MG toward `target_aim` so the gunner seat never
/// freezes when seat 0 (Driver) is occupied, idle, or lagging.
pub(in crate::vehicles) fn step_top_mg_aim(
    vehicle: &mut ServerVehicle,
    seat_index: u8,
    target_aim: Vec3,
    dt_secs: f32,
) {
    let custom_slew = vehicle
        .spec
        .seat_weapon(seat_index)
        .filter(|w| w.slew_deg_per_sec > 0.0)
        .map(|w| w.slew_deg_per_sec);
    if vehicle.is_destroyed()
        || dt_secs <= 0.0
        || (vehicle.spec.top_mg_damage <= 0 && custom_slew.is_none())
    {
        return;
    }
    let max_mg_slew = custom_slew.unwrap_or(vehicle.spec.top_mg_slew_deg_per_sec) * dt_secs;
    let mg_base_yaw = if vehicle.spec.top_mg_attached_to_turret() {
        vehicle.move_state.turret_yaw
    } else {
        vehicle.move_state.hull_angles.y
    };
    let seat = vehicle.spec.seats.get(usize::from(seat_index)).or_else(|| {
        vehicle
            .spec
            .seats
            .iter()
            .find(|s| s.role == SeatRole::Gunner)
    });
    if let Some(seat) = seat {
        vehicle.move_state.top_mg_yaw = slew_relative_yaw_deg(
            mg_base_yaw,
            vehicle.move_state.top_mg_yaw,
            target_aim.y,
            max_mg_slew,
            seat.yaw_min_deg,
            seat.yaw_max_deg,
        );
        let target_pitch = target_aim.x.clamp(seat.pitch_min_deg, seat.pitch_max_deg);
        let delta =
            (target_pitch - vehicle.move_state.top_mg_pitch).clamp(-max_mg_slew, max_mg_slew);
        vehicle.move_state.top_mg_pitch =
            (vehicle.move_state.top_mg_pitch + delta).clamp(seat.pitch_min_deg, seat.pitch_max_deg);
    } else {
        vehicle.move_state.top_mg_yaw =
            approach_angle_deg(vehicle.move_state.top_mg_yaw, target_aim.y, max_mg_slew);
    }
}

/// Last-resort exit position when `find_clear_exit_origin_with_spec` finds no clear side, ring,
/// or roof spot.
///
/// Only when a ceiling also blocks the roof does the player stay at the seat, where oriented hull
/// traces allow sliding out rather than embedding permanently in world geometry.
pub(in crate::vehicles) fn ceiling_checked_exit_fallback(
    vehicle: &ServerVehicle,
    seat_index: u8,
    world: &dyn CollisionWorld,
) -> Vec3 {
    let world_clear = |spot: Vec3| {
        let tr = world.trace_world_and_entities(
            spot,
            spot,
            STAND_MINS,
            STAND_MAXS,
            vehicle.entity_num,
            MASK_PLAYERSOLID,
            true,
        );
        !tr.start_solid && !tr.all_solid
    };
    let roof = vehicle_roof_exit_origin_with_spec(&vehicle.move_state, &vehicle.spec, seat_index);
    if world_clear(roof) {
        return roof;
    }
    let seat =
        vehicle_seat_world_transform_with_spec(&vehicle.move_state, &vehicle.spec, seat_index)
            .map(|pose| pose.origin)
            .filter(|origin| origin.is_finite() && world_clear(*origin));
    tracing::warn!(
        vehicle = vehicle.entity_num,
        seat = seat_index,
        at_seat = seat.is_some(),
        "no clear vehicle exit spot; crew left on the hull roof or at the seat"
    );
    seat.unwrap_or(roof)
}

pub(in crate::vehicles) fn settle_vehicle_on_ground(
    vehicle: &mut ServerVehicle,
    world: &dyn CollisionWorld,
) {
    if vehicle.spec.class.can_float() {
        let origin = vehicle.move_state.origin;
        let draft = vehicle.spec.buoyancy.map_or(16.0, |b| b.draft.max(1.0));
        // Probe slightly below the keel so watercraft spawned right at `origin.z == water_z`
        // (e.g. `z = 0.0` on a sea-level ocean plane) detect `CONTENTS_WATER` instead of
        // probing `+2 u` above the waterline into air and dropping onto the seabed.
        let probe_z = origin.z + vehicle.spec.hull_mins.z - 4.0;
        if (world.point_contents_world_and_entities(
            Vec3::new(origin.x, origin.y, probe_z),
            vehicle.entity_num,
        ) & CONTENTS_WATER)
            != 0
        {
            let mut lo = probe_z;
            let mut hi = (origin.z + vehicle.spec.hull_maxs.z + 128.0).max(lo + draft + 16.0);
            if (world.point_contents_world_and_entities(
                Vec3::new(origin.x, origin.y, hi),
                vehicle.entity_num,
            ) & CONTENTS_WATER)
                == 0
            {
                for _ in 0..12 {
                    let mid = 0.5 * (lo + hi);
                    if (world.point_contents_world_and_entities(
                        Vec3::new(origin.x, origin.y, mid),
                        vehicle.entity_num,
                    ) & CONTENTS_WATER)
                        != 0
                    {
                        lo = mid;
                    } else {
                        hi = mid;
                    }
                }
            }
            let water_z = lo;
            vehicle.move_state.origin.z = water_z - draft - vehicle.spec.hull_mins.z;
            vehicle.move_state.grounded = true;
            return;
        }
    }
    let start = vehicle.move_state.origin + Vec3::new(0.0, 0.0, 16.0);
    let end = vehicle.move_state.origin - Vec3::new(0.0, 0.0, 256.0);
    let tr = world.trace_world_and_entities(
        start,
        end,
        vehicle.spec.hull_mins,
        vehicle.spec.hull_maxs,
        vehicle.entity_num,
        MASK_PLAYERSOLID,
        false,
    );
    if tr.fraction < 1.0 && !tr.all_solid && !tr.start_solid {
        vehicle.move_state.origin = tr.end_pos;
        vehicle.move_state.grounded = true;
        if tr.plane_normal.z > 0.5 {
            vehicle.move_state.ground_normal = tr.plane_normal.normalize_or_zero();
        }
    }
}
