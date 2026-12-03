//! Server-authoritative Native drivable multi-crew vehicles & Tank Arena game host
//! (issue #58 / plan §7b).
//!
//! Provides:
//! - Map entity lump parsing for `vehicle_spawn` pads and Axis/Allies/DM player spawns.
//! - Shared seat management (`+activate` enter/exit with `find_clear_exit_origin`, `seat [N]` (1-based)
//!   switching, team ownership enforcement).
//! - Authoritative `bg_vmove` stepping at fixed `pmove_msec = 8` against [`CollisionWorld`],
//!   keeping `bg_pmove` bit-identical for infantry.
//! - Multi-crew combat:
//!   - **Tank seat 0 (Driver / Main Gunner):** tracked drive, turret slew, main cannon projectile /
//!     direct + explosive splash damage with reload cooldown.
//!   - **Tank seat 1 (Top MG Gunner):** independent turret-roof MG hitscan fire with heat /
//!     overheat lockout, exposed to enemy fire.
//!   - **Transport Truck seat 0 (Driver) + seats 1..=6 (Rear-Bed Passengers):** wheeled troop
//!     transport where passengers move with the truck, fire personal weapons, and bail out cleanly.
//! - Engineer pliers/wrench repair, destruction/wreck ejection, and timed vehicle respawn.
//! - Rolling seat-parented antilag history (`<= MAX_ANTILAG_REWIND_MS`) for rewinding exposed
//!   occupant hitboxes during lag-compensated hit checks.
//! - [`TrackedEntity`] export with `vehicle_exposed_occupants` for [`crate::interest`] LOS
//!   filtering and coarse out-of-sight vehicle audio quantization.

use std::collections::{HashMap, VecDeque};

use etgold_net::{
    EntityState, NATIVE_MAX_CLIENTS, PlayerState, PlayerVehicleSeat, VehicleNetState,
    WIRE_MAX_VEHICLE_SEATS, angle2short, buttons, encode_entity_vehicle_seat,
    encode_player_vehicle_seat, short2angle,
};
use etgold_physics::{
    Buttons, CONTENTS_SOLID, CollisionWorld, ENTITYNUM_NONE, LinkedEntity, MASK_PLAYERSOLID,
    MASK_SHOT, PERS_TEAM, PmType, PmoveConfig, PmoveInput, PmovePlayerState, PmoveWorld,
    STAND_MAXS, STAND_MINS, STAND_VIEWHEIGHT, STAT_HEALTH, SeatRole, TraceResult, VehicleMoveInput,
    VehicleMoveState, VehicleType, VmoveConfig, WButtons, angle_vectors, find_clear_exit_origin,
    pmove, tank_cannon_muzzle, tank_top_mg_muzzle, vehicle_seat_world_transform, vehicle_spec,
    vehicle_world_bounds, vmove,
};
use glam::Vec3;

use crate::error::ServerError;
use crate::vote::CallVoteManager;
use crate::game_abi::{GameEngineBridge, GameHost};
use crate::interest::{EntityTeam, TrackedEntity, quantize_out_of_sight_sound_origin};
use crate::timing::{MAX_ANTILAG_REWIND_MS, native_pmove_config};
use crate::world::tokenize_entity_string;

/// First entity slot reserved for Native drivable vehicles (leaves `0..128` for clients and
/// `128..512` for map triggers/inline models).
pub const VEHICLE_ENTITY_BASE: i32 = 512;

/// Maximum distance (Quake units) from a vehicle hull center within which `+activate` boards it.
pub const VEHICLE_ENTER_RADIUS: f32 = 220.0;

/// Maximum distance (Quake units) for an engineer to repair a damaged friendly vehicle with pliers.
pub const VEHICLE_REPAIR_RADIUS: f32 = 180.0;

/// Engineer wrench repair rate in hull HP per second.
pub const VEHICLE_REPAIR_HP_PER_SEC: f32 = 40.0;

/// W:ET `WP_PLIERS` weapon ID used for engineer wrench repair.
pub const WP_PLIERS: i32 = 29;

/// Maximum trace range (Quake units) for Tank main cannon, top MG, and passenger personal weapons.
pub const VEHICLE_WEAPON_MAX_RANGE: f32 = 24_000.0;

/// Passenger personal-weapon fire interval in milliseconds.
const PASSENGER_WEAPON_INTERVAL_MS: i32 = 140;

/// Passenger personal-weapon hitscan damage per shot.
const PASSENGER_WEAPON_DAMAGE: i32 = 18;

/// Maximum entries retained in each vehicle's antilag rewind ring (~500 ms at 20 Hz + margin).
const MAX_ANTILAG_SAMPLES: usize = 32;

/// Parsed `vehicle_spawn` map entity definition.
#[derive(Debug, Clone, PartialEq)]
pub struct VehicleSpawnDef {
    /// Vehicle archetype (`Tank` or `TransportTruck`).
    pub vehicle_type: VehicleType,
    /// Initial team ownership (`Neutral`, `Axis`, or `Allies`).
    pub team: EntityTeam,
    /// Spawn origin in native Z-up Quake units.
    pub origin: Vec3,
    /// Initial hull yaw angle in degrees.
    pub yaw_deg: f32,
    /// Delay in milliseconds after destruction before respawning.
    pub respawn_ms: i32,
}

/// Parsed player spawn point from the map entity lump.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerSpawnDef {
    /// Spawn team (`Neutral` for `info_player_deathmatch`).
    pub team: EntityTeam,
    /// Spawn origin in Z-up Quake units.
    pub origin: Vec3,
    /// Initial facing yaw in degrees.
    pub yaw_deg: f32,
}

/// Kind of vehicle audio event emitted by the simulation for spatial/LOS sound routing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VehicleSoundKind {
    /// Engine idle/drive rumble.
    Engine,
    /// Tank main cannon blast.
    MainCannonFire,
    /// Tank top-mounted MG shot.
    TopMgFire,
    /// Vehicle destruction explosion.
    Explosion,
    /// Engineer wrench repair tick.
    Repair,
}

/// Vehicle sound cue emitted on a tick, supporting coarse out-of-sight quantization (plan §10.2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VehicleSoundEvent {
    /// Source vehicle entity number.
    pub vehicle_entity_num: i32,
    /// Audio cue type.
    pub kind: VehicleSoundKind,
    /// True Z-up world origin of the sound.
    pub origin: Vec3,
    /// Server timestamp in milliseconds.
    pub server_time_ms: i32,
}

impl VehicleSoundEvent {
    /// Return the exact origin when the vehicle is in line of sight, or a coarsely quantized
    /// position (`COARSE_SOUND_QUANT_STEP = 128`) when occluded (plan §7b.3, §10.2).
    #[must_use]
    pub fn origin_for_observer(&self, vehicle_visible: bool) -> Vec3 {
        if vehicle_visible {
            self.origin
        } else {
            quantize_out_of_sight_sound_origin(self.origin)
        }
    }
}

/// Historical vehicle & exposed-occupant pose sample for lag-compensated hit rewinding.
#[derive(Debug, Clone)]
pub struct VehicleAntilagSample {
    /// Server timestamp in milliseconds.
    pub server_time_ms: i32,
    /// Hull origin at `server_time_ms`.
    pub hull_origin: Vec3,
    /// World AABB bounds `(mins, maxs)` at `server_time_ms`.
    pub hull_bounds: (Vec3, Vec3),
    /// Exposed occupant positions `(client_num, seat_index, world_origin)`.
    pub exposed_occupants: Vec<(i32, u8, Vec3)>,
}

/// Live server-side state for one drivable vehicle instance.
#[derive(Debug, Clone)]
pub struct ServerVehicle {
    /// Networked entity slot (`VEHICLE_ENTITY_BASE + index`).
    pub entity_num: i32,
    /// Original spawn pad parameters used for respawning after destruction.
    pub spawn: VehicleSpawnDef,
    /// Active team affiliation (inherited from `spawn.team`, or neutral until captured/entered).
    pub team: EntityTeam,
    /// Deterministic `bg_vmove` kinematic state.
    pub move_state: VehicleMoveState,
    /// Current hull health (`0` when destroyed wreck).
    pub health: i32,
    /// Occupant client slot per seat (`0..seats.len()`).
    pub occupants: [Option<i32>; WIRE_MAX_VEHICLE_SEATS],
    /// Server timestamp when the Tank main cannon is next ready to fire.
    pub cannon_ready_time: i32,
    /// Server timestamp when the Tank top MG can next fire.
    pub top_mg_next_fire_time: i32,
    /// Accumulated top MG heat (`0.0..=255.0`).
    pub top_mg_heat: f32,
    /// `true` while the top MG is locked out due to overheating.
    pub top_mg_overheated: bool,
    /// Transient flag: main cannon fired during the latest tick.
    pub cannon_fired_this_tick: bool,
    /// Transient flag: top MG fired during the latest tick.
    pub mg_fired_this_tick: bool,
    /// Server timestamp when a destroyed wreck respawns (`0` while intact).
    pub respawn_at_ms: i32,
    /// Fractional repair HP accumulator for smooth engineer wrench repairs.
    pub repair_remainder: f32,
    /// Rolling antilag history ring for hull & seat-parented occupant hitboxes.
    pub antilag_history: VecDeque<VehicleAntilagSample>,
}

impl ServerVehicle {
    /// Spawn an intact [`ServerVehicle`] from `spawn` at `level_time`.
    #[must_use]
    pub fn from_spawn(entity_num: i32, spawn: VehicleSpawnDef, level_time: i32) -> Self {
        let spec = vehicle_spec(spawn.vehicle_type);
        Self {
            entity_num,
            team: spawn.team,
            move_state: VehicleMoveState::spawn(
                spawn.vehicle_type,
                spawn.origin,
                spawn.yaw_deg,
                level_time,
            ),
            health: spec.max_health,
            occupants: [None; WIRE_MAX_VEHICLE_SEATS],
            cannon_ready_time: level_time,
            top_mg_next_fire_time: level_time,
            top_mg_heat: 0.0,
            top_mg_overheated: false,
            cannon_fired_this_tick: false,
            mg_fired_this_tick: false,
            respawn_at_ms: 0,
            repair_remainder: 0.0,
            antilag_history: VecDeque::with_capacity(MAX_ANTILAG_SAMPLES),
            spawn,
        }
    }

    /// Number of valid seats on this vehicle.
    #[must_use]
    pub const fn seat_count(&self) -> usize {
        vehicle_spec(self.move_state.vehicle_type).seats.len()
    }

    /// Returns `true` when destroyed (wreck awaiting respawn).
    #[must_use]
    pub const fn is_destroyed(&self) -> bool {
        self.move_state.destroyed || self.health <= 0
    }

    /// Find the lowest free seat index, if any.
    #[must_use]
    pub fn first_free_seat(&self) -> Option<u8> {
        let count = self.seat_count().min(WIRE_MAX_VEHICLE_SEATS);
        (0..count)
            .find(|&i| self.occupants[i].is_none())
            .map(|i| i as u8)
    }

    /// Check whether `team` is allowed to board this vehicle.
    #[must_use]
    pub fn can_team_enter(&self, team: EntityTeam) -> bool {
        if self.is_destroyed() {
            return false;
        }
        if self.team != EntityTeam::Neutral && team != EntityTeam::Neutral && self.team != team {
            return false;
        }
        true
    }

    /// Effective team of the vehicle (team lock if set, otherwise derived from active crew).
    #[must_use]
    pub fn effective_team(&self, player_teams: &HashMap<i32, EntityTeam>) -> EntityTeam {
        if self.team != EntityTeam::Neutral {
            return self.team;
        }
        for occ in self.occupants.iter().take(self.seat_count()).flatten() {
            if let Some(&t) = player_teams.get(occ)
                && t != EntityTeam::Neutral
            {
                return t;
            }
        }
        EntityTeam::Neutral
    }

    /// List client numbers of currently exposed occupants (Tank top MG gunner, Truck passengers).
    #[must_use]
    pub fn exposed_occupants(&self) -> Vec<i32> {
        let spec = vehicle_spec(self.move_state.vehicle_type);
        let mut out = Vec::new();
        for (idx, seat) in spec.seats.iter().enumerate() {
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
        let spec = vehicle_spec(self.move_state.vehicle_type);
        let mut exposed = Vec::new();
        for (idx, seat) in spec.seats.iter().enumerate() {
            if seat.exposed
                && let Some(client_num) = self.occupants.get(idx).copied().flatten()
                && let Some(pose) = vehicle_seat_world_transform(&self.move_state, idx as u8)
            {
                exposed.push((client_num, idx as u8, pose.origin));
            }
        }
        if self.antilag_history.len() >= MAX_ANTILAG_SAMPLES {
            self.antilag_history.pop_front();
        }
        self.antilag_history.push_back(VehicleAntilagSample {
            server_time_ms,
            hull_origin: self.move_state.origin,
            hull_bounds: vehicle_world_bounds(&self.move_state),
            exposed_occupants: exposed,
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

    /// Encode this vehicle into a [`VehicleNetState`] for snapshot replication.
    #[must_use]
    pub fn to_net_state(&self, level_time: i32) -> VehicleNetState {
        let spec = vehicle_spec(self.move_state.vehicle_type);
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

        VehicleNetState {
            entity_num: self.entity_num,
            vehicle_type_id: self.move_state.vehicle_type.to_wire_u8(),
            team_num: team_to_wire(self.team),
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

    /// Encode this vehicle into a networked [`EntityState`].
    #[must_use]
    pub fn to_entity_state(&self, level_time: i32) -> EntityState {
        let spec = vehicle_spec(self.move_state.vehicle_type);
        let solid = encode_box_solid(spec.hull_mins, spec.hull_maxs);
        self.to_net_state(level_time)
            .to_entity_state(level_time, solid)
    }

    /// Build a [`LinkedEntity`] collider representing this vehicle hull in [`CollisionWorld`].
    #[must_use]
    pub fn to_linked_entity(&self) -> LinkedEntity {
        let spec = vehicle_spec(self.move_state.vehicle_type);
        let (abs_mins, abs_maxs) = vehicle_world_bounds(&self.move_state);
        LinkedEntity {
            entity_num: self.entity_num,
            origin: self.move_state.origin,
            angles_deg: self.move_state.hull_angles,
            mins: spec.hull_mins,
            maxs: spec.hull_maxs,
            abs_mins,
            abs_maxs,
            contents: CONTENTS_SOLID,
            inline_model: None,
            owner_num: ENTITYNUM_NONE,
            linked: true,
        }
    }

    /// Reset this vehicle back to intact state at its original [`VehicleSpawnDef`].
    pub fn respawn(&mut self, level_time: i32) {
        let spec = vehicle_spec(self.spawn.vehicle_type);
        self.team = self.spawn.team;
        self.move_state = VehicleMoveState::spawn(
            self.spawn.vehicle_type,
            self.spawn.origin,
            self.spawn.yaw_deg,
            level_time,
        );
        self.health = spec.max_health;
        self.occupants = [None; WIRE_MAX_VEHICLE_SEATS];
        self.cannon_ready_time = level_time;
        self.top_mg_next_fire_time = level_time;
        self.top_mg_heat = 0.0;
        self.top_mg_overheated = false;
        self.cannon_fired_this_tick = false;
        self.mg_fired_this_tick = false;
        self.respawn_at_ms = 0;
        self.repair_remainder = 0.0;
        self.antilag_history.clear();
    }
}

/// Parse all `vehicle_spawn` entities from an id Tech 3 / `.egw` entity lump string.
#[must_use]
pub fn parse_vehicle_spawns(entity_string: &str) -> Vec<VehicleSpawnDef> {
    let mut spawns = Vec::new();
    for props in parse_entity_blocks(entity_string) {
        let Some(classname) = props.get("classname") else {
            continue;
        };
        if !classname.eq_ignore_ascii_case("vehicle_spawn") {
            continue;
        }
        let vtype = props
            .get("vehicle_type")
            .and_then(|s| VehicleType::parse(s))
            .unwrap_or(VehicleType::Tank);
        let team = props
            .get("team")
            .map(|s| parse_team(s))
            .unwrap_or(EntityTeam::Neutral);
        let origin = props
            .get("origin")
            .and_then(|s| parse_vec3(s))
            .unwrap_or(Vec3::ZERO);
        let yaw_deg = props
            .get("angle")
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let respawn_ms = props
            .get("respawn_time")
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite() && *v > 0.0)
            .map_or(vehicle_spec(vtype).default_respawn_ms, |secs| {
                (secs * 1000.0).round() as i32
            });

        spawns.push(VehicleSpawnDef {
            vehicle_type: vtype,
            team,
            origin,
            yaw_deg,
            respawn_ms,
        });
    }
    spawns
}

/// Parse player spawn entities (`team_CTF_redspawn`, `team_CTF_bluespawn`,
/// `info_player_deathmatch`) from a map entity lump string.
#[must_use]
pub fn parse_player_spawns(entity_string: &str) -> Vec<PlayerSpawnDef> {
    let mut out = Vec::new();
    for props in parse_entity_blocks(entity_string) {
        let Some(classname) = props.get("classname") else {
            continue;
        };
        let team = if classname.eq_ignore_ascii_case("team_CTF_redspawn") {
            EntityTeam::Axis
        } else if classname.eq_ignore_ascii_case("team_CTF_bluespawn") {
            EntityTeam::Allies
        } else if classname.eq_ignore_ascii_case("info_player_deathmatch") {
            EntityTeam::Neutral
        } else {
            continue;
        };
        let origin = props
            .get("origin")
            .and_then(|s| parse_vec3(s))
            .unwrap_or(Vec3::ZERO);
        let yaw_deg = props
            .get("angle")
            .and_then(|s| s.trim().parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        out.push(PlayerSpawnDef {
            team,
            origin,
            yaw_deg,
        });
    }
    out
}

fn parse_entity_blocks(entity_string: &str) -> Vec<HashMap<String, String>> {
    let tokens = tokenize_entity_string(entity_string);
    let mut blocks = Vec::new();
    let mut i = 0usize;
    while i < tokens.len() {
        if tokens[i] != "{" {
            i += 1;
            continue;
        }
        i += 1;
        let mut map = HashMap::new();
        while i < tokens.len() && tokens[i] != "}" {
            let key = tokens[i].to_ascii_lowercase();
            i += 1;
            if i < tokens.len() && tokens[i] != "}" {
                let val = tokens[i].clone();
                i += 1;
                map.insert(key, val);
            }
        }
        if i < tokens.len() && tokens[i] == "}" {
            i += 1;
        }
        if !map.is_empty() {
            blocks.push(map);
        }
    }
    blocks
}

fn parse_team(raw: &str) -> EntityTeam {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("axis") || t.eq_ignore_ascii_case("red") || t == "1" {
        EntityTeam::Axis
    } else if t.eq_ignore_ascii_case("allies") || t.eq_ignore_ascii_case("blue") || t == "2" {
        EntityTeam::Allies
    } else {
        EntityTeam::Neutral
    }
}

/// `CS_PLAYERS`: first per-client player-info configstring (W:ET / ET:Legacy layout).
const CS_PLAYERS: u16 = 689;

/// Publish `client_num`'s `CS_PLAYERS` infostring (`n` name, `t` team, `c` class) so clients
/// see the player on a team instead of spectating.
fn publish_player_info(engine: &mut dyn GameEngineBridge, client_num: i32, team: EntityTeam) {
    let Ok(offset) = u16::try_from(client_num) else {
        return;
    };
    let userinfo = engine.get_userinfo(client_num);
    let name: String = etgold_cvar::info_value(&userinfo, "name")
        .unwrap_or("")
        .chars()
        .filter(|c| !matches!(c, '\\' | '"' | ';') && !c.is_control())
        .take(36)
        .collect();
    let name = if name.trim().is_empty() {
        format!("Player{client_num}")
    } else {
        name
    };
    let value = format!("n\\{name}\\t\\{}\\c\\0", team_to_wire(team));
    engine.set_configstring(CS_PLAYERS + offset, &value);
}

const fn team_to_wire(team: EntityTeam) -> i32 {
    match team {
        EntityTeam::Neutral => 0,
        EntityTeam::Axis => 1,
        EntityTeam::Allies => 2,
    }
}

fn parse_vec3(raw: &str) -> Option<Vec3> {
    let mut parts = raw.split_whitespace();
    let x = parts.next()?.parse::<f32>().ok()?;
    let y = parts.next()?.parse::<f32>().ok()?;
    let z = parts.next()?.parse::<f32>().ok()?;
    if x.is_finite() && y.is_finite() && z.is_finite() {
        Some(Vec3::new(x, y, z))
    } else {
        None
    }
}

fn encode_box_solid(mins: Vec3, maxs: Vec3) -> i32 {
    let x = (maxs.x.abs().max(maxs.y.abs()) as i32).clamp(1, 255);
    let zd = ((-mins.z) as i32).clamp(1, 255);
    let zu = ((maxs.z + 32.0) as i32).clamp(1, 255);
    (zu << 16) | (zd << 8) | x
}

/// Delay (ms) before a killed player respawns at their motor pool in Tank Arena.
const PLAYER_RESPAWN_DELAY_MS: i32 = 3_000;

/// Per-player server state tracked by [`NativeVehicleGameHost`].
#[derive(Debug, Clone)]
struct NativePlayer {
    pm_ps: PmovePlayerState,
    wire_ps: PlayerState,
    team: EntityTeam,
    health: i32,
    seat: Option<PlayerVehicleSeat>,
    prev_activate_down: bool,
    next_personal_fire_ms: i32,
    last_aim_angles: Vec3,
    last_raw_cmd_angles: [i32; 3],
    last_cmd_time: i32,
    respawn_at_ms: i32,
}

/// Settle a freshly spawned or respawned vehicle down onto solid ground so it does not hover
/// above its spawn pad.
fn settle_vehicle_on_ground(vehicle: &mut ServerVehicle, world: &dyn CollisionWorld) {
    let spec = vehicle_spec(vehicle.move_state.vehicle_type);
    let start = vehicle.move_state.origin + Vec3::new(0.0, 0.0, 16.0);
    let end = vehicle.move_state.origin - Vec3::new(0.0, 0.0, 256.0);
    let tr = world.trace_world_and_entities(
        start,
        end,
        spec.hull_mins,
        spec.hull_maxs,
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

/// Compute `delta_angles` shorts so `cmd_angles + delta_angles == target_angles`
/// (`SetClientViewAngle`).
fn compute_delta_angles(target_deg: Vec3, raw_cmd_angles: [i32; 3]) -> ([i32; 3], Vec3) {
    let target_shorts = [
        i32::from(angle2short(target_deg.x)),
        i32::from(angle2short(target_deg.y)),
        i32::from(angle2short(target_deg.z)),
    ];
    let delta_wire = [
        i32::from((target_shorts[0].wrapping_sub(raw_cmd_angles[0])) as i16),
        i32::from((target_shorts[1].wrapping_sub(raw_cmd_angles[1])) as i16),
        i32::from((target_shorts[2].wrapping_sub(raw_cmd_angles[2])) as i16),
    ];
    let delta_deg = Vec3::new(
        short2angle(delta_wire[0] as i16),
        short2angle(delta_wire[1] as i16),
        short2angle(delta_wire[2] as i16),
    );
    (delta_wire, delta_deg)
}

struct CollisionWorldPmoveAdapter<'a>(&'a dyn CollisionWorld);

impl PmoveWorld for CollisionWorldPmoveAdapter<'_> {
    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        content_mask: u32,
    ) -> TraceResult {
        self.0
            .trace_world_and_entities(start, end, mins, maxs, ENTITYNUM_NONE, content_mask, true)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        self.0
            .point_contents_world_and_entities(point, ENTITYNUM_NONE)
    }
}

/// Pure-Rust Native game host with multi-crew drivable vehicles and Tank Arena support
/// (issue #58 / plan §7b).
///
/// Implements [`GameHost`] so [`crate::DedicatedServer`] can run Tank Arena (and any `.egw` map
/// with `vehicle_spawn` entities) end-to-end with both human clients and the load-test swarm.
#[derive(Debug)]
pub struct NativeVehicleGameHost {
    players: HashMap<i32, NativePlayer>,
    vehicles: Vec<ServerVehicle>,
    player_spawns: Vec<PlayerSpawnDef>,
    pmove_config: PmoveConfig,
    vmove_config: VmoveConfig,
    last_frame_time: i32,
    sound_events: Vec<VehicleSoundEvent>,
    votes: CallVoteManager,
}

impl Default for NativeVehicleGameHost {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeVehicleGameHost {
    /// Construct a new [`NativeVehicleGameHost`] configured with Native forced `pmove_fixed 1` /
    /// `pmove_msec 8`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            players: HashMap::new(),
            vehicles: Vec::new(),
            player_spawns: Vec::new(),
            pmove_config: native_pmove_config(),
            vmove_config: VmoveConfig::default(),
            last_frame_time: 0,
            sound_events: Vec::new(),
            votes: CallVoteManager::default(),
        }
    }

    /// Borrow all live server vehicles.
    #[must_use]
    pub fn vehicles(&self) -> &[ServerVehicle] {
        &self.vehicles
    }

    /// Look up a vehicle by entity number.
    #[must_use]
    pub fn vehicle_by_entity(&self, entity_num: i32) -> Option<&ServerVehicle> {
        self.vehicles.iter().find(|v| v.entity_num == entity_num)
    }

    /// Return a player's active vehicle seat binding, if seated.
    #[must_use]
    pub fn player_seat(&self, client_num: i32) -> Option<PlayerVehicleSeat> {
        self.players.get(&client_num).and_then(|p| p.seat)
    }

    /// Return a player's current health.
    #[must_use]
    pub fn player_health(&self, client_num: i32) -> Option<i32> {
        self.players.get(&client_num).map(|p| p.health)
    }

    /// Return sound cues emitted during the most recent frame (for spatial/LOS audio routing).
    #[must_use]
    pub fn last_sound_events(&self) -> &[VehicleSoundEvent] {
        &self.sound_events
    }

    /// Build [`TrackedEntity`] records for every active player and vehicle, including
    /// `vehicle_exposed_occupants` for [`crate::interest::select_entities_for_observer`].
    #[must_use]
    pub fn tracked_entities(&self, level_time: i32) -> Vec<TrackedEntity> {
        let player_teams: HashMap<i32, EntityTeam> =
            self.players.iter().map(|(&c, p)| (c, p.team)).collect();
        let mut out = Vec::with_capacity(self.players.len() + self.vehicles.len());

        for (&client_num, player) in &self.players {
            let es = self.player_entity_state(client_num, player);
            out.push(TrackedEntity::new(
                es,
                player.team,
                true,
                STAND_MINS,
                STAND_MAXS,
            ));
        }

        for vehicle in &self.vehicles {
            let es = vehicle.to_entity_state(level_time);
            let spec = vehicle_spec(vehicle.move_state.vehicle_type);
            let team = vehicle.effective_team(&player_teams);
            let tracked = TrackedEntity::new(es, team, false, spec.hull_mins, spec.hull_maxs)
                .with_vehicle(vehicle.exposed_occupants());
            out.push(tracked);
        }

        out.sort_by_key(|t| t.state.number);
        out
    }

    /// Attempt to board the nearest enterable vehicle within [`VEHICLE_ENTER_RADIUS`].
    pub fn try_enter_nearest_vehicle(&mut self, client_num: i32) -> Option<PlayerVehicleSeat> {
        let (origin, team, already_seated, alive) = {
            let p = self.players.get(&client_num)?;
            (p.pm_ps.origin, p.team, p.seat.is_some(), p.health > 0)
        };
        if already_seated || !alive {
            return None;
        }

        let mut best: Option<(usize, f32, u8)> = None;
        for (idx, vehicle) in self.vehicles.iter().enumerate() {
            if !vehicle.can_team_enter(team) {
                continue;
            }
            let dist = vehicle.move_state.origin.distance(origin);
            if dist > VEHICLE_ENTER_RADIUS {
                continue;
            }
            let Some(seat_idx) = vehicle.first_free_seat() else {
                continue;
            };
            if best.is_none_or(|(_, best_d, _)| dist < best_d) {
                best = Some((idx, dist, seat_idx));
            }
        }

        let (v_idx, _, seat_idx) = best?;
        let vehicle = &mut self.vehicles[v_idx];
        vehicle.occupants[usize::from(seat_idx)] = Some(client_num);
        let binding = PlayerVehicleSeat {
            vehicle_entity_num: vehicle.entity_num,
            seat_index: seat_idx,
        };
        let pose = vehicle_seat_world_transform(&vehicle.move_state, seat_idx);

        if let Some(player) = self.players.get_mut(&client_num) {
            player.seat = Some(binding);
            if let Some(pose) = pose {
                player.pm_ps.origin = pose.origin;
                player.pm_ps.velocity = vehicle.move_state.velocity;
                player.wire_ps.origin = pose.origin;
                player.wire_ps.velocity = vehicle.move_state.velocity;
            }
            encode_player_vehicle_seat(&mut player.wire_ps, Some(binding));
        }

        Some(binding)
    }

    /// Disembark `client_num` from their current vehicle onto a clear, non-solid world position.
    pub fn exit_vehicle(&mut self, client_num: i32, world: &dyn CollisionWorld) -> bool {
        let Some(binding) = self.players.get(&client_num).and_then(|p| p.seat) else {
            return false;
        };
        let Some(vehicle) = self
            .vehicles
            .iter_mut()
            .find(|v| v.entity_num == binding.vehicle_entity_num)
        else {
            if let Some(player) = self.players.get_mut(&client_num) {
                player.seat = None;
                encode_player_vehicle_seat(&mut player.wire_ps, None);
            }
            return false;
        };

        let exit_pos = find_clear_exit_origin(
            &vehicle.move_state,
            binding.seat_index,
            world,
            vehicle.entity_num,
        )
        .unwrap_or(vehicle.move_state.origin + Vec3::new(0.0, 0.0, 96.0));

        if let Some(slot) = vehicle.occupants.get_mut(usize::from(binding.seat_index))
            && *slot == Some(client_num)
        {
            *slot = None;
        }

        if let Some(player) = self.players.get_mut(&client_num) {
            player.seat = None;
            player.pm_ps.origin = exit_pos;
            player.pm_ps.velocity = Vec3::ZERO;
            player.wire_ps.origin = exit_pos;
            player.wire_ps.velocity = Vec3::ZERO;
            encode_player_vehicle_seat(&mut player.wire_ps, None);
        }
        true
    }

    /// Switch `client_num` to `requested_seat` (or next open seat when `None`) inside their current
    /// vehicle.
    pub fn switch_seat(&mut self, client_num: i32, requested_seat: Option<u8>) -> Option<u8> {
        let binding = self.players.get(&client_num)?.seat?;
        let vehicle = self
            .vehicles
            .iter_mut()
            .find(|v| v.entity_num == binding.vehicle_entity_num)?;
        if vehicle.is_destroyed() {
            return None;
        }
        let count = vehicle.seat_count();
        let target_seat = if let Some(req) = requested_seat {
            let idx = usize::from(req);
            if idx < count && vehicle.occupants[idx].is_none() {
                Some(req)
            } else {
                None
            }
        } else {
            (1..count).find_map(|offset| {
                let candidate = (usize::from(binding.seat_index) + offset) % count;
                vehicle.occupants[candidate]
                    .is_none()
                    .then_some(candidate as u8)
            })
        }?;

        vehicle.occupants[usize::from(binding.seat_index)] = None;
        vehicle.occupants[usize::from(target_seat)] = Some(client_num);
        let new_binding = PlayerVehicleSeat {
            vehicle_entity_num: vehicle.entity_num,
            seat_index: target_seat,
        };
        let pose = vehicle_seat_world_transform(&vehicle.move_state, target_seat);

        if let Some(player) = self.players.get_mut(&client_num) {
            player.seat = Some(new_binding);
            if let Some(pose) = pose {
                player.pm_ps.origin = pose.origin;
                player.wire_ps.origin = pose.origin;
            }
            encode_player_vehicle_seat(&mut player.wire_ps, Some(new_binding));
        }
        Some(target_seat)
    }

    /// Apply `damage` to vehicle `vehicle_entity_num`, ejecting occupants and scheduling respawn if
    /// destroyed.
    pub fn damage_vehicle(
        &mut self,
        vehicle_entity_num: i32,
        damage: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) -> bool {
        if damage <= 0 {
            return false;
        }
        let Some(v_idx) = self
            .vehicles
            .iter()
            .position(|v| v.entity_num == vehicle_entity_num)
        else {
            return false;
        };
        if self.vehicles[v_idx].is_destroyed() {
            return false;
        }
        self.vehicles[v_idx].health = (self.vehicles[v_idx].health - damage).max(0);
        if self.vehicles[v_idx].health > 0 {
            return false;
        }

        // Vehicle destroyed -> enter wreck state, eject all occupants, schedule respawn.
        self.vehicles[v_idx].move_state.destroyed = true;
        self.vehicles[v_idx].respawn_at_ms =
            level_time.saturating_add(self.vehicles[v_idx].spawn.respawn_ms);
        let origin = self.vehicles[v_idx].move_state.origin;
        self.sound_events.push(VehicleSoundEvent {
            vehicle_entity_num,
            kind: VehicleSoundKind::Explosion,
            origin,
            server_time_ms: level_time,
        });

        let ejected: Vec<i32> = self.vehicles[v_idx]
            .occupants
            .iter()
            .flatten()
            .copied()
            .collect();
        for occ in ejected {
            self.exit_vehicle(occ, world);
            if let Some(p) = self.players.get_mut(&occ) {
                p.health = (p.health - 50).max(1);
                p.wire_ps.stats[STAT_HEALTH] = p.health as i16;
            }
        }
        true
    }

    /// Repair the nearest damaged friendly or neutral vehicle within [`VEHICLE_REPAIR_RADIUS`].
    pub fn repair_nearest_vehicle(
        &mut self,
        client_num: i32,
        dt_secs: f32,
        level_time: i32,
    ) -> Option<i32> {
        let (origin, team, seated) = {
            let p = self.players.get(&client_num)?;
            (p.pm_ps.origin, p.team, p.seat.is_some())
        };
        if seated || dt_secs <= 0.0 {
            return None;
        }

        let mut best_idx = None;
        let mut best_dist = VEHICLE_REPAIR_RADIUS;
        for (idx, v) in self.vehicles.iter().enumerate() {
            if v.is_destroyed() || !v.can_team_enter(team) {
                continue;
            }
            let max_hp = vehicle_spec(v.move_state.vehicle_type).max_health;
            if v.health >= max_hp {
                continue;
            }
            let d = v.move_state.origin.distance(origin);
            if d <= best_dist {
                best_dist = d;
                best_idx = Some(idx);
            }
        }

        let idx = best_idx?;
        let v = &mut self.vehicles[idx];
        let max_hp = vehicle_spec(v.move_state.vehicle_type).max_health;
        v.repair_remainder += VEHICLE_REPAIR_HP_PER_SEC * dt_secs;
        let whole = v.repair_remainder.floor() as i32;
        if whole > 0 {
            v.repair_remainder -= whole as f32;
            v.health = (v.health + whole).min(max_hp);
            self.sound_events.push(VehicleSoundEvent {
                vehicle_entity_num: v.entity_num,
                kind: VehicleSoundKind::Repair,
                origin: v.move_state.origin,
                server_time_ms: level_time,
            });
        }
        Some(v.health)
    }

    fn pick_spawn_for(&self, client_num: i32, team: EntityTeam) -> (Vec3, f32) {
        let team_spawns: Vec<&PlayerSpawnDef> = self
            .player_spawns
            .iter()
            .filter(|s| s.team == team)
            .collect();
        if !team_spawns.is_empty() {
            let idx = (client_num.max(0) as usize) % team_spawns.len();
            return (team_spawns[idx].origin, team_spawns[idx].yaw_deg);
        }
        if !self.player_spawns.is_empty() {
            let idx = (client_num.max(0) as usize) % self.player_spawns.len();
            return (
                self.player_spawns[idx].origin,
                self.player_spawns[idx].yaw_deg,
            );
        }
        (Vec3::new(0.0, 0.0, 48.0), 0.0)
    }

    fn player_entity_state(&self, client_num: i32, player: &NativePlayer) -> EntityState {
        let mut es = EntityState {
            number: client_num,
            e_type: 1, // ET_PLAYER
            client_num,
            team_num: team_to_wire(player.team),
            solid: encode_box_solid(STAND_MINS, STAND_MAXS),
            ..Default::default()
        };
        es.pos.tr_base = player.wire_ps.origin;
        es.pos.tr_delta = player.wire_ps.velocity;
        es.apos.tr_base = player.wire_ps.viewangles;
        encode_entity_vehicle_seat(&mut es, player.seat);
        es
    }

    fn fire_tank_cannon(
        &mut self,
        vehicle_idx: usize,
        shooter_client: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let spec = vehicle_spec(self.vehicles[vehicle_idx].move_state.vehicle_type);
        if spec.main_cannon_damage <= 0 || level_time < self.vehicles[vehicle_idx].cannon_ready_time
        {
            return;
        }
        let Some((muzzle, dir)) = tank_cannon_muzzle(&self.vehicles[vehicle_idx].move_state) else {
            return;
        };
        let vehicle_ent = self.vehicles[vehicle_idx].entity_num;
        self.vehicles[vehicle_idx].cannon_ready_time =
            level_time.saturating_add(spec.main_cannon_reload_ms);
        self.vehicles[vehicle_idx].cannon_fired_this_tick = true;
        self.sound_events.push(VehicleSoundEvent {
            vehicle_entity_num: vehicle_ent,
            kind: VehicleSoundKind::MainCannonFire,
            origin: muzzle,
            server_time_ms: level_time,
        });

        let end = muzzle + dir * VEHICLE_WEAPON_MAX_RANGE;
        let tr = world.trace_world_and_entities(
            muzzle,
            end,
            Vec3::ZERO,
            Vec3::ZERO,
            vehicle_ent,
            MASK_SHOT,
            false,
        );
        let impact = tr.end_pos;

        // Direct + explosive splash damage to vehicles in radius (excluding self).
        let splash_r = spec.main_cannon_splash_radius.max(1.0);
        let targets: Vec<(i32, i32)> = self
            .vehicles
            .iter()
            .filter(|v| v.entity_num != vehicle_ent && !v.is_destroyed())
            .filter_map(|v| {
                let d = v.move_state.origin.distance(impact);
                if tr.entity_num == v.entity_num {
                    Some((v.entity_num, spec.main_cannon_damage))
                } else if d <= splash_r {
                    let falloff = (1.0 - d / splash_r).clamp(0.15, 1.0);
                    Some((
                        v.entity_num,
                        (spec.main_cannon_damage as f32 * falloff) as i32,
                    ))
                } else {
                    None
                }
            })
            .collect();

        for (target_ent, dmg) in targets {
            self.damage_vehicle(target_ent, dmg, level_time, world);
        }

        // Splash damage to nearby infantry and exposed occupants.
        let shooter_team = self
            .players
            .get(&shooter_client)
            .map_or(EntityTeam::Neutral, |p| p.team);
        let mut killed = Vec::new();
        for (&cid, player) in &mut self.players {
            if cid == shooter_client || player.health <= 0 {
                continue;
            }
            if shooter_team != EntityTeam::Neutral && player.team == shooter_team {
                continue;
            }
            let d = player.wire_ps.origin.distance(impact);
            if d <= splash_r {
                let falloff = (1.0 - d / splash_r).clamp(0.1, 1.0);
                let dmg = (spec.main_cannon_damage as f32 * falloff) as i32;
                player.health = (player.health - dmg).max(0);
                player.wire_ps.stats[STAT_HEALTH] = player.health as i16;
                if player.health <= 0 {
                    killed.push(cid);
                }
            }
        }
        for cid in killed {
            self.kill_player(cid, level_time, world);
        }
    }

    fn fire_tank_top_mg(
        &mut self,
        vehicle_idx: usize,
        shooter_client: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let spec = vehicle_spec(self.vehicles[vehicle_idx].move_state.vehicle_type);
        if spec.top_mg_damage <= 0
            || self.vehicles[vehicle_idx].top_mg_overheated
            || level_time < self.vehicles[vehicle_idx].top_mg_next_fire_time
        {
            return;
        }
        let Some((muzzle, dir)) = tank_top_mg_muzzle(&self.vehicles[vehicle_idx].move_state) else {
            return;
        };
        let vehicle_ent = self.vehicles[vehicle_idx].entity_num;
        self.vehicles[vehicle_idx].top_mg_next_fire_time =
            level_time.saturating_add(spec.top_mg_fire_interval_ms);
        self.vehicles[vehicle_idx].top_mg_heat = (self.vehicles[vehicle_idx].top_mg_heat
            + f32::from(spec.top_mg_heat_per_shot))
        .min(255.0);
        if self.vehicles[vehicle_idx].top_mg_heat >= 255.0 {
            self.vehicles[vehicle_idx].top_mg_overheated = true;
        }
        self.vehicles[vehicle_idx].mg_fired_this_tick = true;
        self.sound_events.push(VehicleSoundEvent {
            vehicle_entity_num: vehicle_ent,
            kind: VehicleSoundKind::TopMgFire,
            origin: muzzle,
            server_time_ms: level_time,
        });

        self.apply_hitscan_ray(
            shooter_client,
            vehicle_ent,
            muzzle,
            dir,
            spec.top_mg_damage,
            level_time,
            world,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_hitscan_ray(
        &mut self,
        shooter_client: i32,
        pass_ent: i32,
        origin: Vec3,
        dir: Vec3,
        damage: i32,
        level_time: i32,
        world: &dyn CollisionWorld,
    ) {
        let end = origin + dir * VEHICLE_WEAPON_MAX_RANGE;
        let tr = world.trace_world_and_entities(
            origin,
            end,
            Vec3::ZERO,
            Vec3::ZERO,
            pass_ent,
            MASK_SHOT,
            false,
        );
        let max_t = origin.distance(tr.end_pos);
        let shooter_team = self
            .players
            .get(&shooter_client)
            .map_or(EntityTeam::Neutral, |p| p.team);

        // Check exposed enemies (infantry + exposed vehicle occupants) along the ray.
        let mut hit_player: Option<(i32, f32)> = None;
        for (&cid, player) in &self.players {
            if cid == shooter_client || player.health <= 0 {
                continue;
            }
            if shooter_team != EntityTeam::Neutral && player.team == shooter_team {
                continue;
            }
            if let Some(seat) = player.seat
                && let Some(v) = self.vehicle_by_entity(seat.vehicle_entity_num)
                && !vehicle_spec(v.move_state.vehicle_type)
                    .seats
                    .get(usize::from(seat.seat_index))
                    .is_some_and(|s| s.exposed)
            {
                // Enclosed seat (Tank driver) is protected from small-arms fire.
                continue;
            }
            let to_p = (player.wire_ps.origin + Vec3::new(0.0, 0.0, 24.0)) - origin;
            let along = to_p.dot(dir);
            if along <= 0.0 || along > max_t {
                continue;
            }
            let perp_sq = (to_p - dir * along).length_squared();
            if perp_sq <= 28.0 * 28.0 && hit_player.is_none_or(|(_, best)| along < best) {
                hit_player = Some((cid, along));
            }
        }

        if let Some((victim, _)) = hit_player {
            let mut died = false;
            if let Some(p) = self.players.get_mut(&victim) {
                p.health = (p.health - damage).max(0);
                p.wire_ps.stats[STAT_HEALTH] = p.health as i16;
                died = p.health <= 0;
            }
            if died {
                self.kill_player(victim, level_time, world);
            }
            return;
        }

        // Light weapons can still damage soft-skinned vehicles (e.g. Transport Truck).
        if tr.entity_num >= VEHICLE_ENTITY_BASE
            && let Some(v) = self.vehicle_by_entity(tr.entity_num)
            && v.move_state.vehicle_type == VehicleType::TransportTruck
        {
            self.damage_vehicle(tr.entity_num, damage / 2, level_time, world);
        }
    }

    fn kill_player(&mut self, client_num: i32, level_time: i32, world: &dyn CollisionWorld) {
        self.exit_vehicle(client_num, world);
        if let Some(p) = self.players.get_mut(&client_num) {
            p.health = 0;
            p.wire_ps.stats[STAT_HEALTH] = 0;
            p.pm_ps.pm_type = PmType::Dead;
            p.wire_ps.pm_type = PmType::Dead as i32;
            p.pm_ps.velocity = Vec3::ZERO;
            p.wire_ps.velocity = Vec3::ZERO;
            p.respawn_at_ms = level_time.saturating_add(PLAYER_RESPAWN_DELAY_MS);
        }
    }

    fn respawn_player(&mut self, client_num: i32, level_time: i32) {
        let Some((team, raw_angles)) = self
            .players
            .get(&client_num)
            .map(|p| (p.team, p.last_raw_cmd_angles))
        else {
            return;
        };
        let (origin, yaw_deg) = self.pick_spawn_for(client_num, team);
        let target_angles = Vec3::new(0.0, yaw_deg, 0.0);
        let (delta_wire, delta_deg) = compute_delta_angles(target_angles, raw_angles);
        if let Some(p) = self.players.get_mut(&client_num) {
            p.health = 100;
            p.respawn_at_ms = 0;
            p.seat = None;
            p.pm_ps.pm_type = PmType::Normal;
            p.pm_ps.origin = origin;
            p.pm_ps.velocity = Vec3::ZERO;
            p.pm_ps.view_angles = target_angles;
            p.pm_ps.delta_angles = delta_deg;
            p.pm_ps.command_time = level_time;
            p.wire_ps.pm_type = PmType::Normal as i32;
            p.wire_ps.origin = origin;
            p.wire_ps.velocity = Vec3::ZERO;
            p.wire_ps.viewangles = target_angles;
            p.wire_ps.delta_angles = delta_wire;
            p.wire_ps.stats[STAT_HEALTH] = 100;
            p.last_aim_angles = target_angles;
            encode_player_vehicle_seat(&mut p.wire_ps, None);
        }
    }

    fn sync_seated_player_transforms(&mut self) {
        for vehicle in &self.vehicles {
            for (seat_idx, occ) in vehicle
                .occupants
                .iter()
                .enumerate()
                .take(vehicle.seat_count())
            {
                let Some(cid) = occ else {
                    continue;
                };
                if let Some(pose) =
                    vehicle_seat_world_transform(&vehicle.move_state, seat_idx as u8)
                    && let Some(player) = self.players.get_mut(cid)
                {
                    player.pm_ps.origin = pose.origin;
                    player.pm_ps.velocity = vehicle.move_state.velocity;
                    player.wire_ps.origin = pose.origin;
                    player.wire_ps.velocity = vehicle.move_state.velocity;
                    player.wire_ps.cur_weap_heat = vehicle.top_mg_heat.round() as i32;
                }
            }
        }
    }
}

impl GameHost for NativeVehicleGameHost {
    fn init(
        &mut self,
        level_time: i32,
        _random_seed: i32,
        _restart: bool,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        for v in self.vehicles.drain(..) {
            engine.unlink_entity(v.entity_num);
        }
        self.players.clear();
        self.sound_events.clear();
        self.votes.reset(engine);
        self.last_frame_time = level_time;

        let ent_str = engine.collision_world().entity_string().to_owned();
        self.player_spawns = parse_player_spawns(&ent_str);
        let vehicle_spawns = parse_vehicle_spawns(&ent_str);

        for (idx, spawn) in vehicle_spawns.into_iter().enumerate() {
            let ent_num = VEHICLE_ENTITY_BASE + idx as i32;
            let mut vehicle = ServerVehicle::from_spawn(ent_num, spawn, level_time);
            settle_vehicle_on_ground(&mut vehicle, engine.collision_world());
            let linked = vehicle.to_linked_entity();
            self.vehicles.push(vehicle);
            engine.link_entity(linked);
        }

        Ok(())
    }

    fn shutdown(&mut self, _restart: bool, engine: &mut dyn GameEngineBridge) {
        for v in self.vehicles.drain(..) {
            engine.unlink_entity(v.entity_num);
        }
        self.players.clear();
        self.sound_events.clear();
        self.last_frame_time = 0;
        self.votes.clear_local();
    }

    fn client_connect(
        &mut self,
        _client_num: i32,
        _first_time: bool,
        _is_bot: bool,
        _engine: &mut dyn GameEngineBridge,
    ) -> Result<Option<String>, ServerError> {
        Ok(None)
    }

    fn client_begin(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let team = if client_num % 2 == 0 {
            EntityTeam::Axis
        } else {
            EntityTeam::Allies
        };
        let (spawn_origin, yaw_deg) = self.pick_spawn_for(client_num, team);
        let now = self.last_frame_time;
        let target_angles = Vec3::new(0.0, yaw_deg, 0.0);
        let (delta_wire, delta_deg) = compute_delta_angles(target_angles, [0; 3]);
        let pm_ps = PmovePlayerState {
            origin: spawn_origin,
            view_angles: target_angles,
            delta_angles: delta_deg,
            command_time: now,
            view_height: STAND_VIEWHEIGHT,
            ..Default::default()
        };
        let mut wire_ps = PlayerState {
            client_num,
            origin: spawn_origin,
            viewangles: target_angles,
            delta_angles: delta_wire,
            command_time: now,
            viewheight: STAND_VIEWHEIGHT,
            team_num: team_to_wire(team),
            ..Default::default()
        };
        wire_ps.stats[STAT_HEALTH] = 100;
        // `ps.persistant[PERS_TEAM]`: clients treat a player without a team as a spectator.
        wire_ps.persistant[PERS_TEAM] = team_to_wire(team) as i16;

        self.players.insert(
            client_num,
            NativePlayer {
                pm_ps,
                wire_ps,
                team,
                health: 100,
                seat: None,
                prev_activate_down: false,
                next_personal_fire_ms: now,
                last_aim_angles: target_angles,
                last_raw_cmd_angles: [0; 3],
                last_cmd_time: now,
                respawn_at_ms: 0,
            },
        );
        publish_player_info(engine, client_num, team);
        Ok(())
    }

    fn client_userinfo_changed(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        if let Some(team) = self.players.get(&client_num).map(|p| p.team) {
            publish_player_info(engine, client_num, team);
        }
        Ok(())
    }

    fn client_disconnect(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let world = engine.collision_world();
        self.exit_vehicle(client_num, world);
        self.players.remove(&client_num);
        if let Ok(offset) = u16::try_from(client_num) {
            engine.set_configstring(CS_PLAYERS + offset, "");
        }
        self.votes
            .client_disconnected(client_num, self.players.len(), engine);
        Ok(())
    }

    fn client_command(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        if self.votes.handle_client_command(
            client_num,
            self.players.len(),
            self.last_frame_time,
            engine,
        ) {
            return Ok(());
        }
        let cmd = engine.argv(0);
        if cmd.eq_ignore_ascii_case("seat") {
            // `seat <N>` is 1-based like the seat list on the vehicle HUD; bare `seat` cycles
            // to the next free seat.
            let requested = if engine.argc() >= 2 {
                engine
                    .argv(1)
                    .parse::<u8>()
                    .ok()
                    .and_then(|n| n.checked_sub(1))
            } else {
                None
            };
            let _ = self.switch_seat(client_num, requested);
        } else if cmd.eq_ignore_ascii_case("team") && engine.argc() >= 2 {
            let new_team = parse_team(&engine.argv(1));
            if new_team != EntityTeam::Neutral {
                let world = engine.collision_world();
                self.exit_vehicle(client_num, world);
                let (origin, yaw) = self.pick_spawn_for(client_num, new_team);
                let target_angles = Vec3::new(0.0, yaw, 0.0);
                let raw_angles = self
                    .players
                    .get(&client_num)
                    .map_or([0; 3], |p| p.last_raw_cmd_angles);
                let (delta_wire, delta_deg) = compute_delta_angles(target_angles, raw_angles);
                if let Some(p) = self.players.get_mut(&client_num) {
                    p.team = new_team;
                    p.health = 100;
                    p.respawn_at_ms = 0;
                    p.pm_ps.pm_type = PmType::Normal;
                    p.pm_ps.origin = origin;
                    p.pm_ps.velocity = Vec3::ZERO;
                    p.pm_ps.view_angles = target_angles;
                    p.pm_ps.delta_angles = delta_deg;
                    p.wire_ps.pm_type = PmType::Normal as i32;
                    p.wire_ps.origin = origin;
                    p.wire_ps.velocity = Vec3::ZERO;
                    p.wire_ps.viewangles = target_angles;
                    p.wire_ps.delta_angles = delta_wire;
                    p.wire_ps.stats[STAT_HEALTH] = 100;
                    p.wire_ps.team_num = team_to_wire(new_team);
                    p.wire_ps.persistant[PERS_TEAM] = team_to_wire(new_team) as i16;
                    p.last_aim_angles = target_angles;
                }
                publish_player_info(engine, client_num, new_team);
            }
        }
        Ok(())
    }

    fn client_think(
        &mut self,
        client_num: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let cmd = engine.get_usercmd(client_num);
        let Some((prev_activate, alive, delta_wire)) = self
            .players
            .get(&client_num)
            .map(|p| (p.prev_activate_down, p.health > 0, p.wire_ps.delta_angles))
        else {
            return Ok(());
        };

        let activate_down = (cmd.buttons & buttons::BUTTON_ACTIVATE) != 0;
        let activate_pressed = activate_down && !prev_activate;
        if let Some(p) = self.players.get_mut(&client_num) {
            p.prev_activate_down = activate_down;
            p.last_raw_cmd_angles = cmd.angles;
        }

        if !alive {
            if let Some(p) = self.players.get_mut(&client_num) {
                p.pm_ps.command_time = cmd.server_time;
                p.wire_ps.command_time = cmd.server_time;
                p.last_cmd_time = cmd.server_time;
            }
            return Ok(());
        }

        if activate_pressed {
            if self.player_seat(client_num).is_some() {
                let world = engine.collision_world();
                self.exit_vehicle(client_num, world);
            } else {
                let _ = self.try_enter_nearest_vehicle(client_num);
            }
        }

        let raw_angles = Vec3::new(
            short2angle(cmd.angles[0] as i16),
            short2angle(cmd.angles[1] as i16),
            short2angle(cmd.angles[2] as i16),
        );
        let aim_angles = Vec3::new(
            short2angle((cmd.angles[0].wrapping_add(delta_wire[0])) as i16),
            short2angle((cmd.angles[1].wrapping_add(delta_wire[1])) as i16),
            short2angle((cmd.angles[2].wrapping_add(delta_wire[2])) as i16),
        );
        let attack_down = (cmd.buttons & buttons::BUTTON_ATTACK) != 0;
        let level_time = cmd.server_time.max(self.last_frame_time);

        let seat = self.player_seat(client_num);
        if let Some(binding) = seat {
            if let Some(p) = self.players.get_mut(&client_num) {
                p.last_aim_angles = aim_angles;
                p.last_cmd_time = cmd.server_time;
                p.pm_ps.command_time = cmd.server_time;
                p.wire_ps.command_time = cmd.server_time;
                p.wire_ps.viewangles = aim_angles;
            }
            let Some(v_idx) = self
                .vehicles
                .iter()
                .position(|v| v.entity_num == binding.vehicle_entity_num)
            else {
                return Ok(());
            };
            let spec = vehicle_spec(self.vehicles[v_idx].move_state.vehicle_type);
            let role = spec
                .seats
                .get(usize::from(binding.seat_index))
                .map(|s| s.role);

            match role {
                Some(SeatRole::Driver | SeatRole::DriverGunner) => {
                    let top_gunner_aim = self.vehicles[v_idx]
                        .occupants
                        .get(1)
                        .copied()
                        .flatten()
                        .and_then(|cid| self.players.get(&cid))
                        .map(|p| p.last_aim_angles);
                    let v_input = VehicleMoveInput {
                        server_time: cmd.server_time,
                        forward_move: cmd.forward_move,
                        right_move: cmd.right_move,
                        up_move: cmd.up_move,
                        driver_aim_angles: aim_angles,
                        has_driver: true,
                        top_gunner_aim_angles: top_gunner_aim,
                    };
                    let ent_num = self.vehicles[v_idx].entity_num;
                    vmove(
                        &mut self.vehicles[v_idx].move_state,
                        &v_input,
                        engine.collision_world(),
                        ent_num,
                        &self.vmove_config,
                    );
                    engine.link_entity(self.vehicles[v_idx].to_linked_entity());
                    self.sync_seated_player_transforms();

                    if attack_down && role == Some(SeatRole::DriverGunner) {
                        let world = engine.collision_world();
                        self.fire_tank_cannon(v_idx, client_num, level_time, world);
                    }
                }
                Some(SeatRole::Gunner) => {
                    // Independent Top MG aiming & firing even when seat 0 (driver) is empty.
                    let has_driver = self.vehicles[v_idx].occupants[0].is_some();
                    if !has_driver {
                        let v_input = VehicleMoveInput {
                            server_time: cmd.server_time,
                            forward_move: 0,
                            right_move: 0,
                            up_move: 0,
                            driver_aim_angles: Vec3::ZERO,
                            has_driver: false,
                            top_gunner_aim_angles: Some(aim_angles),
                        };
                        let ent_num = self.vehicles[v_idx].entity_num;
                        vmove(
                            &mut self.vehicles[v_idx].move_state,
                            &v_input,
                            engine.collision_world(),
                            ent_num,
                            &self.vmove_config,
                        );
                        engine.link_entity(self.vehicles[v_idx].to_linked_entity());
                    }
                    self.sync_seated_player_transforms();

                    if attack_down {
                        let world = engine.collision_world();
                        self.fire_tank_top_mg(v_idx, client_num, level_time, world);
                    }
                }
                Some(SeatRole::Passenger) => {
                    self.sync_seated_player_transforms();
                    if attack_down {
                        let can_fire = self
                            .players
                            .get(&client_num)
                            .is_some_and(|p| level_time >= p.next_personal_fire_ms);
                        if can_fire
                            && let Some(pose) = vehicle_seat_world_transform(
                                &self.vehicles[v_idx].move_state,
                                binding.seat_index,
                            )
                        {
                            if let Some(p) = self.players.get_mut(&client_num) {
                                p.next_personal_fire_ms =
                                    level_time.saturating_add(PASSENGER_WEAPON_INTERVAL_MS);
                            }
                            let (dir, _, _) = angle_vectors(aim_angles);
                            let vehicle_ent = self.vehicles[v_idx].entity_num;
                            let world = engine.collision_world();
                            self.apply_hitscan_ray(
                                client_num,
                                vehicle_ent,
                                pose.eye_origin,
                                dir.normalize_or_zero(),
                                PASSENGER_WEAPON_DAMAGE,
                                level_time,
                                world,
                            );
                        }
                    }
                }
                None => {}
            }
            return Ok(());
        }

        // Infantry movement (`bg_pmove`, bit-identical with stock ET).
        let dt_ms = self
            .players
            .get(&client_num)
            .map_or(0, |p| (cmd.server_time - p.last_cmd_time).clamp(0, 200));
        if let Some(player) = self.players.get_mut(&client_num) {
            player.last_aim_angles = aim_angles;
            player.last_cmd_time = cmd.server_time;
            let input = PmoveInput {
                server_time: cmd.server_time,
                angles: raw_angles,
                buttons: Buttons::from_bits_truncate(u32::from(cmd.buttons)),
                wbuttons: WButtons::from_bits_truncate(u32::from(cmd.wbuttons)),
                forward_move: cmd.forward_move,
                right_move: cmd.right_move,
                up_move: cmd.up_move,
                double_tap: i32::from(cmd.double_tap),
                weapon: i32::from(cmd.weapon),
            };
            let world_adapter = CollisionWorldPmoveAdapter(engine.collision_world());
            pmove(
                &mut player.pm_ps,
                &input,
                &world_adapter,
                &self.pmove_config,
            );
            player.wire_ps.command_time = player.pm_ps.command_time;
            player.wire_ps.origin = player.pm_ps.origin;
            player.wire_ps.velocity = player.pm_ps.velocity;
            player.wire_ps.viewangles = player.pm_ps.view_angles;
            player.wire_ps.viewheight = player.pm_ps.view_height;
            player.wire_ps.ground_entity_num = player.pm_ps.ground_entity_num;
            player.wire_ps.pm_flags = player.pm_ps.pm_flags.bits() as i32;
            player.wire_ps.weapon = i32::from(cmd.weapon);
        }

        // Engineer pliers/wrench repair when attacking near a damaged friendly vehicle.
        if attack_down && i32::from(cmd.weapon) == WP_PLIERS && dt_ms > 0 {
            let _ = self.repair_nearest_vehicle(client_num, (dt_ms as f32) * 0.001, level_time);
        }

        Ok(())
    }

    fn run_frame(
        &mut self,
        level_time: i32,
        engine: &mut dyn GameEngineBridge,
    ) -> Result<(), ServerError> {
        let dt_ms = (level_time - self.last_frame_time).clamp(0, 200);
        let dt_secs = (dt_ms as f32) * 0.001;
        self.last_frame_time = level_time;
        self.sound_events.clear();

        // Respawn dead players once their respawn timer expires.
        let to_respawn: Vec<i32> = self
            .players
            .iter()
            .filter(|(_, p)| p.health <= 0 && p.respawn_at_ms > 0 && level_time >= p.respawn_at_ms)
            .map(|(&cid, _)| cid)
            .collect();
        for cid in to_respawn {
            self.respawn_player(cid, level_time);
        }

        for idx in 0..self.vehicles.len() {
            // Reset one-tick muzzle flash cues after previous snapshot emission.
            self.vehicles[idx].cannon_fired_this_tick = false;
            self.vehicles[idx].mg_fired_this_tick = false;

            // Respawn destroyed wrecks once their timer expires.
            if self.vehicles[idx].is_destroyed() {
                if self.vehicles[idx].respawn_at_ms > 0
                    && level_time >= self.vehicles[idx].respawn_at_ms
                {
                    self.vehicles[idx].respawn(level_time);
                    settle_vehicle_on_ground(&mut self.vehicles[idx], engine.collision_world());
                    engine.link_entity(self.vehicles[idx].to_linked_entity());
                }
                continue;
            }

            // Cool down top-mounted MG heat and clear overheat lockout once cooled below 50%.
            let spec = vehicle_spec(self.vehicles[idx].move_state.vehicle_type);
            if spec.top_mg_cool_per_sec > 0.0 && self.vehicles[idx].top_mg_heat > 0.0 {
                self.vehicles[idx].top_mg_heat =
                    (self.vehicles[idx].top_mg_heat - spec.top_mg_cool_per_sec * dt_secs).max(0.0);
                if self.vehicles[idx].top_mg_overheated && self.vehicles[idx].top_mg_heat <= 128.0 {
                    self.vehicles[idx].top_mg_overheated = false;
                }
            }

            // Advance unoccupied vehicles so they brake/coast cleanly onto terrain.
            if self.vehicles[idx].occupants[0].is_none()
                && level_time > self.vehicles[idx].move_state.command_time
            {
                let top_aim = self.vehicles[idx]
                    .occupants
                    .get(1)
                    .copied()
                    .flatten()
                    .and_then(|cid| self.players.get(&cid))
                    .map(|p| p.last_aim_angles);
                let idle_input = VehicleMoveInput {
                    server_time: level_time,
                    forward_move: 0,
                    right_move: 0,
                    up_move: 0,
                    driver_aim_angles: Vec3::ZERO,
                    has_driver: false,
                    top_gunner_aim_angles: top_aim,
                };
                let ent_num = self.vehicles[idx].entity_num;
                vmove(
                    &mut self.vehicles[idx].move_state,
                    &idle_input,
                    engine.collision_world(),
                    ent_num,
                    &self.vmove_config,
                );
                engine.link_entity(self.vehicles[idx].to_linked_entity());
            }

            if self.vehicles[idx].move_state.velocity.length_squared() > 16.0 {
                self.sound_events.push(VehicleSoundEvent {
                    vehicle_entity_num: self.vehicles[idx].entity_num,
                    kind: VehicleSoundKind::Engine,
                    origin: self.vehicles[idx].move_state.origin,
                    server_time_ms: level_time,
                });
            }

            self.vehicles[idx].record_antilag_sample(level_time);
        }

        self.sync_seated_player_transforms();
        self.votes.tick(level_time, self.players.len(), engine);
        Ok(())
    }

    fn console_command(&mut self, _engine: &mut dyn GameEngineBridge) -> Result<bool, ServerError> {
        Ok(false)
    }

    fn client_player_state(&self, client_num: i32) -> PlayerState {
        self.players
            .get(&client_num)
            .map(|p| p.wire_ps.clone())
            .unwrap_or_else(|| PlayerState {
                client_num,
                ..Default::default()
            })
    }

    fn snapshot_entities(&self) -> Vec<EntityState> {
        let mut ents = Vec::with_capacity(self.players.len() + self.vehicles.len());
        for (&client_num, player) in &self.players {
            ents.push(self.player_entity_state(client_num, player));
        }
        for vehicle in &self.vehicles {
            ents.push(vehicle.to_entity_state(self.last_frame_time));
        }
        ents.sort_by_key(|e| e.number);
        ents
    }
}

#[cfg(test)]
mod tests {
    use etgold_bsp::{
        EGW_FORMAT_VERSION, EgwHeightfieldTile, EgwHeightfieldTileData, EgwManifest, EgwSunLight,
    };
    use etgold_net::{
        UserCmd, angle2short, decode_entity_vehicle_seat, decode_player_vehicle_seat,
    };
    use etgold_physics::{EgwCollisionWorld, EgwHeightfieldData};

    use super::*;
    use crate::interest::{
        ClientInterestState, DEFAULT_CELL_SIZE, DEFAULT_SNAPSHOT_MTU_BUDGET, ObserverView,
        SpatialGrid, select_entities_for_observer,
    };

    struct TestBridge {
        world: Box<dyn CollisionWorld>,
        now_ms: i32,
        cmds: HashMap<i32, UserCmd>,
        argv: Vec<String>,
    }

    impl TestBridge {
        fn new(world: EgwCollisionWorld) -> Self {
            Self {
                world: Box::new(world),
                now_ms: 0,
                cmds: HashMap::new(),
                argv: Vec::new(),
            }
        }
    }

    impl GameEngineBridge for TestBridge {
        fn print(&mut self, _text: &str) {}
        fn error(&mut self, _text: &str) {}
        fn milliseconds(&self) -> i32 {
            self.now_ms
        }
        fn cvar_set(&mut self, _name: &str, _value: &str) {}
        fn cvar_integer(&self, _name: &str) -> i32 {
            0
        }
        fn cvar_string(&self, _name: &str) -> String {
            String::new()
        }
        fn argc(&self) -> usize {
            self.argv.len()
        }
        fn argv(&self, index: usize) -> String {
            self.argv.get(index).cloned().unwrap_or_default()
        }
        fn send_console_command(&mut self, _exec_when: i32, _text: &str) {}
        fn drop_client(&mut self, _client_num: i32, _reason: &str) {}
        fn send_server_command(&mut self, _client_num: i32, _text: &str) {}
        fn set_configstring(&mut self, _index: u16, _value: &str) {}
        fn get_configstring(&self, _index: u16) -> String {
            String::new()
        }
        fn get_userinfo(&self, _client_num: i32) -> String {
            String::new()
        }
        fn set_userinfo(&mut self, _client_num: i32, _value: &str) {}
        fn get_serverinfo(&self) -> String {
            String::new()
        }
        fn trace(
            &self,
            start: Vec3,
            end: Vec3,
            mins: Vec3,
            maxs: Vec3,
            pass_entity_num: i32,
            content_mask: u32,
            capsule: bool,
        ) -> TraceResult {
            self.world.trace_world_and_entities(
                start,
                end,
                mins,
                maxs,
                pass_entity_num,
                content_mask,
                capsule,
            )
        }
        fn point_contents(&self, point: Vec3, pass_entity_num: i32) -> u32 {
            self.world
                .point_contents_world_and_entities(point, pass_entity_num)
        }
        fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool {
            self.world.in_pvs(p1, p2)
        }
        fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool {
            self.world.in_pvs_ignore_portals(p1, p2)
        }
        fn adjust_area_portal_state(&mut self, _area1: i32, _area2: i32, _open: bool) {}
        fn areas_connected(&self, area1: i32, area2: i32) -> bool {
            self.world.areas_connected(area1, area2)
        }
        fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32> {
            self.world.entities_in_box(mins, maxs, max_count)
        }
        fn get_usercmd(&self, client_num: i32) -> UserCmd {
            self.cmds.get(&client_num).copied().unwrap_or_default()
        }
        fn next_entity_token(&mut self) -> Option<String> {
            None
        }
        fn fs_get_file_list(&self, _dir: &str, _ext: &str) -> Vec<String> {
            Vec::new()
        }
        fn fs_open_read(&mut self, _path: &str) -> Option<(i32, i32)> {
            None
        }
        fn fs_read(&mut self, _handle: i32, _len: usize) -> Vec<u8> {
            Vec::new()
        }
        fn fs_close(&mut self, _handle: i32) {}
        fn collision_world(&self) -> &dyn CollisionWorld {
            self.world.as_ref()
        }
        fn fatal_error(&self) -> Option<&str> {
            None
        }
    }

    fn tank_arena_test_world() -> EgwCollisionWorld {
        let res = 17u32;
        let tile = EgwHeightfieldTile {
            origin_xy: [-4096.0, -4096.0],
            tile_size: 8192.0,
            resolution: res,
            min_z: -64.0,
            max_z: 64.0,
            height_path: "maps/tank_arena/tile_0.ehf".to_owned(),
            splat_path: None,
            surface_flags: 0,
            material_layers: Vec::new(),
        };
        let data = EgwHeightfieldTileData {
            width: res,
            height: res,
            min_z: -64.0,
            max_z: 64.0,
            samples: vec![u16::MAX / 2; (res * res) as usize],
        };
        let entity_string = r#"
{
"classname" "team_CTF_redspawn"
"origin" "-600 0 32"
"angle" "0"
}
{
"classname" "team_CTF_bluespawn"
"origin" "600 0 32"
"angle" "180"
}
{
"classname" "vehicle_spawn"
"vehicle_type" "tank"
"team" "axis"
"origin" "-520 0 16"
"angle" "0"
"respawn_time" "2"
}
{
"classname" "vehicle_spawn"
"vehicle_type" "transport_truck"
"team" "allies"
"origin" "520 0 16"
"angle" "180"
"respawn_time" "2"
}
"#
        .to_owned();
        let manifest = EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "tank_arena".to_owned(),
            world_mins: [-4096.0, -4096.0, -64.0],
            world_maxs: [4096.0, 4096.0, 1024.0],
            navmesh_path: None,
            entity_string,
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
        EgwCollisionWorld::from_manifest(&manifest, vec![EgwHeightfieldData::new(tile, data)])
    }

    #[test]
    fn multi_crew_tank_truck_combat_repair_wreck_and_los_exposed_occupants() {
        let mut bridge = TestBridge::new(tank_arena_test_world());
        let mut host = NativeVehicleGameHost::new();
        host.init(0, 42, false, &mut bridge).expect("init");
        assert_eq!(host.vehicles().len(), 2);

        // Clients 0 & 2 -> Axis (crew the Tank); Clients 1, 3, 5 -> Allies (crew the Truck).
        for cid in [0, 2, 1, 3, 5] {
            host.client_begin(cid, &mut bridge).expect("begin");
        }

        // Board tank: client 0 -> seat 0 (driver/cannon), client 2 -> seat 1 (top MG).
        let s0 = host
            .try_enter_nearest_vehicle(0)
            .expect("driver enters tank");
        let s2 = host
            .try_enter_nearest_vehicle(2)
            .expect("gunner enters tank");
        assert_eq!(s0.seat_index, 0);
        assert_eq!(s2.seat_index, 1);
        assert_eq!(s0.vehicle_entity_num, s2.vehicle_entity_num);

        // Board truck: client 1 -> driver, clients 3 & 5 -> rear bed passengers.
        let t1 = host.try_enter_nearest_vehicle(1).expect("truck driver");
        let t3 = host.try_enter_nearest_vehicle(3).expect("truck pass 1");
        let t5 = host.try_enter_nearest_vehicle(5).expect("truck pass 2");
        assert_eq!(t1.seat_index, 0);
        assert_eq!(t3.seat_index, 1);
        assert_eq!(t5.seat_index, 2);

        // Verify PlayerState and EntityState seat bindings encode cleanly.
        assert_eq!(
            decode_player_vehicle_seat(&host.client_player_state(0)),
            Some(s0)
        );
        let snap_ents = host.snapshot_entities();
        let es2 = snap_ents
            .iter()
            .find(|e| e.number == 2)
            .expect("client 2 entity");
        assert_eq!(decode_entity_vehicle_seat(es2), Some(s2));

        // Drive the tank forward while top gunner fires independently.
        for step in 1..=20 {
            let t = step * 50;
            bridge.now_ms = t;
            bridge.cmds.insert(
                0,
                UserCmd {
                    server_time: t,
                    forward_move: 127,
                    buttons: if step == 10 {
                        buttons::BUTTON_ATTACK
                    } else {
                        0
                    },
                    angles: [0, angle2short(0.0) as i32, 0],
                    ..Default::default()
                },
            );
            bridge.cmds.insert(
                2,
                UserCmd {
                    server_time: t,
                    buttons: buttons::BUTTON_ATTACK,
                    angles: [0, angle2short(0.0) as i32, 0],
                    ..Default::default()
                },
            );
            host.client_think(0, &mut bridge).expect("driver think");
            host.client_think(2, &mut bridge).expect("gunner think");
            host.run_frame(t, &mut bridge).expect("run_frame");
        }

        let tank = host.vehicle_by_entity(s0.vehicle_entity_num).expect("tank");
        assert!(tank.move_state.origin.x > -480.0, "tank should drive east");
        assert!(tank.top_mg_heat > 0.0, "top MG firing should build heat");
        assert!(!tank.antilag_history.is_empty());

        // Visible vehicle guarantees exposed occupants (top gunner + truck bed passengers) are in LOS.
        let tracked = host.tracked_entities(1000);
        let mut grid = SpatialGrid::new(DEFAULT_CELL_SIZE);
        grid.rebuild(&tracked);
        let observer = ObserverView {
            client_num: 1,
            eye_origin: Vec3::new(520.0, 0.0, 64.0),
            velocity: Vec3::ZERO,
            team: EntityTeam::Allies,
            view_distance: 4096.0,
            byte_budget: DEFAULT_SNAPSHOT_MTU_BUDGET,
        };
        let mut istate = ClientInterestState::new();
        let (selected, visible_enemies) = select_entities_for_observer(
            bridge.collision_world(),
            &grid,
            &tracked,
            &observer,
            &mut istate,
        );
        assert!(selected.iter().any(|e| e.number == s0.vehicle_entity_num));
        assert!(
            visible_enemies.contains(&2),
            "exposed tank top gunner must be visible"
        );

        // Destroy the truck -> ejects all occupants, then respawns after 2s.
        let destroyed =
            host.damage_vehicle(t1.vehicle_entity_num, 500, 1000, bridge.collision_world());
        assert!(destroyed);
        assert!(host.player_seat(1).is_none());
        assert!(host.player_seat(3).is_none());
        assert!(host.player_seat(5).is_none());
        host.run_frame(3500, &mut bridge).expect("respawn frame");
        let truck = host
            .vehicle_by_entity(t1.vehicle_entity_num)
            .expect("truck");
        assert!(!truck.is_destroyed());
        assert_eq!(
            truck.health,
            vehicle_spec(VehicleType::TransportTruck).max_health
        );
    }

    #[test]
    fn client_begin_seeds_clocks_from_level_time_not_process_uptime() {
        let mut bridge = TestBridge::new(tank_arena_test_world());
        // Simulate a long-running server after a map change: process uptime is far ahead of
        // the freshly reset map level_time.
        bridge.now_ms = 600_000;

        let mut host = NativeVehicleGameHost::new();
        host.init(100, 7, false, &mut bridge).expect("init");
        host.run_frame(200, &mut bridge).expect("settle frame");
        host.client_begin(0, &mut bridge).expect("client_begin");

        let player = host.players.get(&0).expect("player 0");
        assert_eq!(player.pm_ps.command_time, 200);
        assert_eq!(player.wire_ps.command_time, 200);
        assert_eq!(player.next_personal_fire_ms, 200);
        assert_eq!(player.last_cmd_time, 200);

        let start_x = player.wire_ps.origin.x;
        for step in 1..=5 {
            let t = 200 + step * 50;
            bridge.cmds.insert(
                0,
                UserCmd {
                    server_time: t,
                    forward_move: 127,
                    angles: [0, angle2short(0.0) as i32, 0],
                    ..Default::default()
                },
            );
            host.client_think(0, &mut bridge).expect("client_think");
        }
        let moved_ps = host.client_player_state(0);
        assert_eq!(moved_ps.command_time, 450);
        assert!(
            moved_ps.origin.x > start_x + 1.0,
            "player must move immediately when level_time < engine.milliseconds()"
        );
    }
}
