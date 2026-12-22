//! `EtGoldNative` vehicle entity and seat-binding wire encoding.
//!
//! Encodes Native-only drivable vehicles into standard [`EntityState`] fields and seated player
//! bindings into [`PlayerState`] / [`EntityState`] without altering a single bit of the Classic
//! `Et260b` or `EtLegacy` wire field tables.
//!
//! ## Vehicle [`EntityState`] wire layout (`e_type == ET_VEHICLE`)
//! - `pos.tr_base` / `pos.tr_delta`: hull origin & velocity (Z-up Quake units)
//! - `apos.tr_base`: hull Euler angles `[pitch, yaw, roll]` degrees
//! - `angles`: `[turret_pitch, turret_yaw, steer_angle_deg]`
//! - `angles2`: `[top_mg_pitch, top_mg_yaw, wheel_spin_deg]`
//! - `modelindex`: vehicle archetype ID (`1 = Tank`, `2 = TransportTruck`)
//! - `team_num`: team (`0 = Neutral`, `1 = Axis`, `2 = Allies`)
//! - `density` (`10 bits`): current hull health (`0..=1023`, `0` = destroyed wreck)
//! - `origin2`: `[max_health as f32, forward_speed, seat_count as f32]`
//! - `powerups` (`16 bits`): occupied-seat bitmask (bit `i` set iff seat `i` is occupied)
//! - `dmg_flags` (`32 bits`): packed status flags (reload 0..255, MG heat 0..255, destroyed,
//!   overheated, muzzle-flash bits)
//! - `time`: cannon reload finish timestamp (server ms)
//! - `time2`: wreck respawn timestamp (server ms; `0` while intact)
//! - `effect1_time` / `effect2_time`: 8 packed occupant client slots (`u8`; `0xFF` = empty,
//!   `0..127` = Native client number)
//!
//! ## Seated Player wire layout
//! - Local [`PlayerState`]: `viewlocked = VIEWLOCK_VEHICLE_BASE + seat_index`,
//!   `viewlocked_ent_num = vehicle_entity_num` (16-bit wire field, fits all 8192 Native entities).
//! - Remote player [`EntityState`]: `e_flags |= EF_VEHICLE_SEATED`,
//!   `other_entity_num = vehicle_entity_num` (13-bit Native entity index),
//!   `other_entity_num2 = i32::from(seat_index) + 1` (`0` when on foot).

use glam::Vec3;
use serde::{Deserialize, Serialize};

use crate::protocol::{EntityState, NATIVE_MAX_CLIENTS, PlayerState, TrajectoryType};

/// Carry a driver's command yaw offset with the actual hull turn. Subtract the
/// quantized headings so fractional turns accumulate without drift across wrap.
#[must_use]
pub fn carry_driver_yaw(delta: i32, before: f32, after: f32) -> i32 {
    let turn = crate::angle2short(after).wrapping_sub(crate::angle2short(before));
    i32::from((delta as i16).wrapping_add(turn))
}

/// Native-only `entityType_t` value for drivable multi-crew vehicles (above stock W:ET's `58`).
pub const ET_VEHICLE: i32 = 60;

/// Native-only `entityState_t.density` marker on an `ET_GENERAL` + `EF_FAKEBMODEL` collider
/// entity: its `origin2..angles2` box is rotated by the entity's yaw (an oriented box, like a
/// vehicle hull) instead of being axis-aligned. Used by `.egw` `egw_objective` solid boxes so
/// client prediction collides with exactly the boxes the server links.
pub const NATIVE_ORIENTED_BOX_DENSITY: i32 = 0x2B5;

/// Base `PlayerState::viewlocked` value indicating the player occupies a vehicle seat
/// (`viewlocked = VIEWLOCK_VEHICLE_BASE + seat_index`, reserving `16..=31`).
pub const VIEWLOCK_VEHICLE_BASE: i32 = 16;

/// Maximum encoded vehicle seat count supported by the packed 8-slot wire map.
pub const WIRE_MAX_VEHICLE_SEATS: usize = 8;

/// Sentinel occupant byte meaning a seat is unoccupied.
pub const SEAT_EMPTY_OCCUPANT: u8 = 0xFF;

/// Native-only entity flag bit (bit 23 of the 24-bit `eFlags` wire field, unused by any
/// `ET_PLAYER` flag) set on seated players' [`EntityState`] records alongside `other_entity_num` /
/// `other_entity_num2`. Must not collide with `EF_TALK` (`0x0000_0200`) or `EF_MOUNTEDTANK`
/// (`0x0000_8000`).
pub const EF_VEHICLE_SEATED: i32 = 0x0080_0000;

/// Packed `dmg_flags` bit: vehicle is currently a destroyed wreck awaiting respawn.
pub const VEHICLE_FLAG_DESTROYED: u32 = 1 << 16;
/// Packed `dmg_flags` bit: top-mounted MG is overheated.
pub const VEHICLE_FLAG_MG_OVERHEATED: u32 = 1 << 17;
/// Packed `dmg_flags` bit: main cannon fired this snapshot window (muzzle flash cue).
pub const VEHICLE_FLAG_CANNON_FIRING: u32 = 1 << 18;
/// Packed `dmg_flags` bit: top-mounted MG fired this snapshot window (muzzle flash cue).
pub const VEHICLE_FLAG_MG_FIRING: u32 = 1 << 19;
/// Packed `dmg_flags` bit: the horn is sounding. The server holds it up for a short
/// window after each blast (longer than one snapshot) and clients play the vehicle definition's
/// horn positionally on its rising edge, so a dropped snapshot can't swallow a blast.
pub const VEHICLE_FLAG_HORN: u32 = 1 << 20;

/// Set or clear [`VEHICLE_FLAG_HORN`] on an encoded vehicle [`EntityState`]. No-op for
/// entities other than `ET_VEHICLE`.
pub fn encode_entity_vehicle_horn(es: &mut EntityState, sounding: bool) {
    if es.e_type != ET_VEHICLE {
        return;
    }
    let mut flags = es.dmg_flags as u32;
    if sounding {
        flags |= VEHICLE_FLAG_HORN;
    } else {
        flags &= !VEHICLE_FLAG_HORN;
    }
    es.dmg_flags = flags as i32;
}

/// `true` when an `ET_VEHICLE` [`EntityState`] carries [`VEHICLE_FLAG_HORN`].
#[must_use]
pub const fn decode_entity_vehicle_horn(es: &EntityState) -> bool {
    es.e_type == ET_VEHICLE && ((es.dmg_flags as u32) & VEHICLE_FLAG_HORN) != 0
}

/// Decoded wire snapshot of a Native drivable vehicle entity (`e_type == ET_VEHICLE`).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct VehicleNetState {
    /// Networked entity slot number (`0..NATIVE_MAX_GENTITIES`).
    pub entity_num: i32,
    /// Archetype wire ID (`1 = Tank`, `2 = TransportTruck`).
    pub vehicle_type_id: u8,
    /// Owning team (`0 = Neutral`, `1 = Axis`, `2 = Allies`).
    pub team_num: i32,
    /// Hull origin in Z-up Quake units.
    pub origin: Vec3,
    /// Hull velocity in Z-up Quake units/sec.
    pub velocity: Vec3,
    /// Hull Euler angles `[pitch, yaw, roll]` in degrees.
    pub hull_angles: Vec3,
    /// Main turret pitch in id Tech 3 degrees.
    pub turret_pitch: f32,
    /// Main turret world yaw in degrees.
    pub turret_yaw: f32,
    /// Steering angle in degrees, including virtual steering for tracks and rudders.
    pub steer_angle_deg: f32,
    /// Top-mounted MG pitch in id Tech 3 degrees.
    pub top_mg_pitch: f32,
    /// Top-mounted MG world yaw in degrees.
    pub top_mg_yaw: f32,
    /// Accumulated wheel/tread rotation phase in degrees.
    pub wheel_spin_deg: f32,
    /// Current hull health (`0` when destroyed).
    pub health: i32,
    /// Maximum hull health.
    pub max_health: i32,
    /// Signed forward speed along hull forward axis (Quake units/sec).
    pub forward_speed: f32,
    /// Number of valid seats on this vehicle (`<= WIRE_MAX_VEHICLE_SEATS`).
    pub seat_count: u8,
    /// Per-seat occupant client slot (`Some(client_num)` or `None`).
    pub occupants: [Option<u8>; WIRE_MAX_VEHICLE_SEATS],
    /// Main cannon reload completion progress (`0..=255`; `255` = ready to fire).
    pub cannon_reload_byte: u8,
    /// Top MG heat level (`0..=255`).
    pub top_mg_heat: u8,
    /// Server timestamp when the main cannon finishes reloading (ms).
    pub cannon_ready_time: i32,
    /// Server timestamp when a destroyed wreck respawns (`0` when intact).
    pub respawn_time: i32,
    /// `true` when destroyed (wreck state).
    pub destroyed: bool,
    /// `true` when the top MG is locked out due to overheat.
    pub mg_overheated: bool,
    /// `true` when the main cannon fired on this tick.
    pub cannon_firing: bool,
    /// `true` when the top MG fired on this tick.
    pub mg_firing: bool,
}

impl Default for VehicleNetState {
    fn default() -> Self {
        Self {
            entity_num: 0,
            vehicle_type_id: 1,
            team_num: 0,
            origin: Vec3::ZERO,
            velocity: Vec3::ZERO,
            hull_angles: Vec3::ZERO,
            turret_pitch: 0.0,
            turret_yaw: 0.0,
            steer_angle_deg: 0.0,
            top_mg_pitch: 0.0,
            top_mg_yaw: 0.0,
            wheel_spin_deg: 0.0,
            health: 0,
            max_health: 0,
            forward_speed: 0.0,
            seat_count: 0,
            occupants: [None; WIRE_MAX_VEHICLE_SEATS],
            cannon_reload_byte: 255,
            top_mg_heat: 0,
            cannon_ready_time: 0,
            respawn_time: 0,
            destroyed: false,
            mg_overheated: false,
            cannon_firing: false,
            mg_firing: false,
        }
    }
}

impl VehicleNetState {
    /// Encode this vehicle snapshot into a standard Protocol 84 / `EtGoldNative` [`EntityState`].
    #[must_use]
    pub fn to_entity_state(&self, server_time: i32, solid: i32) -> EntityState {
        let mut seat_mask: i32 = 0;
        let mut bytes = [SEAT_EMPTY_OCCUPANT; WIRE_MAX_VEHICLE_SEATS];
        let seat_cap = usize::from(self.seat_count).min(WIRE_MAX_VEHICLE_SEATS);
        for (idx, occ) in self.occupants.iter().enumerate().take(seat_cap) {
            if let Some(client_num) = occ
                && usize::from(*client_num) < NATIVE_MAX_CLIENTS
            {
                seat_mask |= 1 << idx;
                bytes[idx] = *client_num;
            }
        }

        let mut flags = u32::from(self.cannon_reload_byte) | (u32::from(self.top_mg_heat) << 8);
        if self.destroyed {
            flags |= VEHICLE_FLAG_DESTROYED;
        }
        if self.mg_overheated {
            flags |= VEHICLE_FLAG_MG_OVERHEATED;
        }
        if self.cannon_firing {
            flags |= VEHICLE_FLAG_CANNON_FIRING;
        }
        if self.mg_firing {
            flags |= VEHICLE_FLAG_MG_FIRING;
        }

        let mut es = EntityState {
            number: self.entity_num,
            e_type: ET_VEHICLE,
            e_flags: 0,
            modelindex: i32::from(self.vehicle_type_id),
            team_num: self.team_num,
            density: self.health.clamp(0, 1023),
            powerups: seat_mask,
            dmg_flags: flags as i32,
            time: self.cannon_ready_time,
            time2: self.respawn_time,
            origin: self.origin,
            origin2: Vec3::new(
                self.max_health as f32,
                self.forward_speed,
                f32::from(self.seat_count),
            ),
            angles: Vec3::new(self.turret_pitch, self.turret_yaw, self.steer_angle_deg),
            angles2: Vec3::new(self.top_mg_pitch, self.top_mg_yaw, self.wheel_spin_deg),
            effect1_time: i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
            effect2_time: i32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            solid,
            ..Default::default()
        };
        es.pos.tr_type = TrajectoryType::Interpolate;
        es.pos.tr_type_raw = TrajectoryType::Interpolate.as_i32();
        es.pos.tr_time = server_time;
        es.pos.tr_base = self.origin;
        es.pos.tr_delta = self.velocity;
        es.apos.tr_type = TrajectoryType::Interpolate;
        es.apos.tr_type_raw = TrajectoryType::Interpolate.as_i32();
        es.apos.tr_time = server_time;
        es.apos.tr_base = self.hull_angles;
        es
    }

    /// Decode a [`VehicleNetState`] from an [`EntityState`] if `es.e_type == ET_VEHICLE`.
    #[must_use]
    pub fn from_entity_state(es: &EntityState) -> Option<Self> {
        if es.e_type != ET_VEHICLE {
            return None;
        }
        let seat_count =
            (es.origin2.z.round() as i32).clamp(0, WIRE_MAX_VEHICLE_SEATS as i32) as u8;
        let lo = es.effect1_time.to_le_bytes();
        let hi = es.effect2_time.to_le_bytes();
        let raw_occ = [lo[0], lo[1], lo[2], lo[3], hi[0], hi[1], hi[2], hi[3]];

        let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
        for idx in 0..usize::from(seat_count) {
            let occupied_bit = (es.powerups & (1 << idx)) != 0;
            let slot = raw_occ[idx];
            if occupied_bit && slot != SEAT_EMPTY_OCCUPANT && usize::from(slot) < NATIVE_MAX_CLIENTS
            {
                occupants[idx] = Some(slot);
            }
        }

        let flags = es.dmg_flags as u32;
        let origin = if es.pos.tr_base != Vec3::ZERO || es.origin == Vec3::ZERO {
            es.pos.tr_base
        } else {
            es.origin
        };

        Some(Self {
            entity_num: es.number,
            vehicle_type_id: es.modelindex.clamp(0, 255) as u8,
            team_num: es.team_num,
            origin,
            velocity: es.pos.tr_delta,
            hull_angles: es.apos.tr_base,
            turret_pitch: es.angles.x,
            turret_yaw: es.angles.y,
            steer_angle_deg: es.angles.z,
            top_mg_pitch: es.angles2.x,
            top_mg_yaw: es.angles2.y,
            wheel_spin_deg: es.angles2.z,
            health: es.density.clamp(0, 1023),
            max_health: es.origin2.x.round().clamp(0.0, 10_000.0) as i32,
            forward_speed: es.origin2.y,
            seat_count,
            occupants,
            cannon_reload_byte: (flags & 0xFF) as u8,
            top_mg_heat: ((flags >> 8) & 0xFF) as u8,
            cannon_ready_time: es.time,
            respawn_time: es.time2,
            destroyed: (flags & VEHICLE_FLAG_DESTROYED) != 0 || es.density <= 0,
            mg_overheated: (flags & VEHICLE_FLAG_MG_OVERHEATED) != 0,
            cannon_firing: (flags & VEHICLE_FLAG_CANNON_FIRING) != 0,
            mg_firing: (flags & VEHICLE_FLAG_MG_FIRING) != 0,
        })
    }

    /// Number of currently occupied seats.
    #[must_use]
    pub fn occupied_count(&self) -> usize {
        self.occupants
            .iter()
            .take(usize::from(self.seat_count))
            .filter(|o| o.is_some())
            .count()
    }
}

/// Vehicle seat binding attached to a player (`vehicle_entity_num`, `seat_index`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct PlayerVehicleSeat {
    /// Networked entity index of the occupied vehicle (`0..NATIVE_MAX_GENTITIES`).
    pub vehicle_entity_num: i32,
    /// Zero-based seat index inside that vehicle (`0..WIRE_MAX_VEHICLE_SEATS`).
    pub seat_index: u8,
}

/// Write a vehicle seat binding into a local [`PlayerState`] (or clear it when `None`).
pub fn encode_player_vehicle_seat(ps: &mut PlayerState, binding: Option<PlayerVehicleSeat>) {
    match binding {
        Some(seat) if usize::from(seat.seat_index) < WIRE_MAX_VEHICLE_SEATS => {
            ps.viewlocked = VIEWLOCK_VEHICLE_BASE + i32::from(seat.seat_index);
            ps.viewlocked_ent_num = seat.vehicle_entity_num;
            ps.e_flags |= EF_VEHICLE_SEATED;
        }
        _ => {
            if ps.viewlocked >= VIEWLOCK_VEHICLE_BASE
                && ps.viewlocked < VIEWLOCK_VEHICLE_BASE + WIRE_MAX_VEHICLE_SEATS as i32
            {
                ps.viewlocked = 0;
                ps.viewlocked_ent_num = 0;
            }
            ps.e_flags &= !EF_VEHICLE_SEATED;
        }
    }
}

/// Read a vehicle seat binding from a local [`PlayerState`], if the player is seated in a vehicle.
#[must_use]
pub const fn decode_player_vehicle_seat(ps: &PlayerState) -> Option<PlayerVehicleSeat> {
    if ps.viewlocked >= VIEWLOCK_VEHICLE_BASE
        && ps.viewlocked < VIEWLOCK_VEHICLE_BASE + WIRE_MAX_VEHICLE_SEATS as i32
    {
        Some(PlayerVehicleSeat {
            vehicle_entity_num: ps.viewlocked_ent_num,
            seat_index: (ps.viewlocked - VIEWLOCK_VEHICLE_BASE) as u8,
        })
    } else {
        None
    }
}

/// Write a vehicle seat binding into a remote player's [`EntityState`] (or clear when `None`).
pub fn encode_entity_vehicle_seat(es: &mut EntityState, binding: Option<PlayerVehicleSeat>) {
    match binding {
        Some(seat) if usize::from(seat.seat_index) < WIRE_MAX_VEHICLE_SEATS => {
            es.e_flags |= EF_VEHICLE_SEATED;
            es.other_entity_num = seat.vehicle_entity_num;
            es.other_entity_num2 = i32::from(seat.seat_index) + 1;
        }
        _ => {
            es.e_flags &= !EF_VEHICLE_SEATED;
            es.other_entity_num = 0;
            es.other_entity_num2 = 0;
        }
    }
}

/// Read a vehicle seat binding from a remote player's [`EntityState`].
#[must_use]
pub const fn decode_entity_vehicle_seat(es: &EntityState) -> Option<PlayerVehicleSeat> {
    if (es.e_flags & EF_VEHICLE_SEATED) != 0
        && es.other_entity_num2 >= 1
        && es.other_entity_num2 <= WIRE_MAX_VEHICLE_SEATS as i32
    {
        Some(PlayerVehicleSeat {
            vehicle_entity_num: es.other_entity_num,
            seat_index: (es.other_entity_num2 - 1) as u8,
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::msg::{MAX_MSGLEN, MsgReader, MsgWriter};
    use crate::protocol::{
        ProtocolProfile, read_delta_entity, read_delta_playerstate, write_delta_entity,
        write_delta_playerstate,
    };

    #[test]
    fn vehicle_entity_state_round_trips_over_etgold_native_delta_wire() {
        let mut occupants = [None; WIRE_MAX_VEHICLE_SEATS];
        occupants[0] = Some(12);
        occupants[1] = Some(99);
        occupants[6] = Some(127);

        let original = VehicleNetState {
            entity_num: 4096,
            vehicle_type_id: 2,
            team_num: 1,
            origin: Vec3::new(-9200.0, 800.0, 32.0),
            velocity: Vec3::new(180.0, -25.0, 0.0),
            hull_angles: Vec3::new(-4.5, 135.0, 2.0),
            turret_pitch: -8.0,
            turret_yaw: 210.0,
            steer_angle_deg: -18.5,
            top_mg_pitch: -24.0,
            top_mg_yaw: 42.0,
            wheel_spin_deg: 270.0,
            health: 245,
            max_health: 300,
            forward_speed: 181.5,
            seat_count: 7,
            occupants,
            cannon_reload_byte: 180,
            top_mg_heat: 92,
            cannon_ready_time: 12_500,
            respawn_time: 0,
            destroyed: false,
            mg_overheated: false,
            cannon_firing: true,
            mg_firing: true,
        };

        let es = original.to_entity_state(10_000, 0x0010_2030);
        let profile = ProtocolProfile::EtGoldNative;
        let mut writer = MsgWriter::new(MAX_MSGLEN);
        write_delta_entity(
            &mut writer,
            &EntityState::default(),
            Some(&es),
            true,
            profile,
        )
        .expect("encode native vehicle entity");
        let bytes = writer.into_bytes();
        let mut reader = MsgReader::new(&bytes);
        let num = reader
            .read_bits(profile.entity_num_bits())
            .expect("read native entity num");
        assert_eq!(num, es.number);
        let decoded_es = read_delta_entity(&mut reader, &EntityState::default(), num, profile)
            .expect("decode native vehicle entity");

        let decoded = VehicleNetState::from_entity_state(&decoded_es).expect("vehicle state");
        assert_eq!(decoded, original);
        assert_eq!(decoded.occupied_count(), 3);
    }

    #[test]
    fn seated_player_bindings_round_trip_over_native_wire() {
        let binding = PlayerVehicleSeat {
            vehicle_entity_num: 5000,
            seat_index: 5,
        };
        let profile = ProtocolProfile::EtGoldNative;

        let mut ps = PlayerState::default();
        encode_player_vehicle_seat(&mut ps, Some(binding));
        let mut writer = MsgWriter::new(MAX_MSGLEN);
        write_delta_playerstate(&mut writer, None, &ps, profile).expect("encode playerstate");
        let bytes = writer.into_bytes();
        let mut reader = MsgReader::new(&bytes);
        let decoded_ps =
            read_delta_playerstate(&mut reader, None, profile).expect("decode native playerstate");
        assert_eq!(decode_player_vehicle_seat(&decoded_ps), Some(binding));

        let mut es = EntityState {
            number: 17,
            e_type: 1,
            ..Default::default()
        };
        encode_entity_vehicle_seat(&mut es, Some(binding));
        let mut ewriter = MsgWriter::new(MAX_MSGLEN);
        write_delta_entity(
            &mut ewriter,
            &EntityState::default(),
            Some(&es),
            true,
            profile,
        )
        .expect("encode seated player entity");
        let ebytes = ewriter.into_bytes();
        let mut ereader = MsgReader::new(&ebytes);
        let num = ereader
            .read_bits(profile.entity_num_bits())
            .expect("read entity num");
        let decoded_es = read_delta_entity(&mut ereader, &EntityState::default(), num, profile)
            .expect("decode native seated player entity");
        assert_eq!(decode_entity_vehicle_seat(&decoded_es), Some(binding));
    }

    #[test]
    fn vehicle_horn_flag_round_trips_without_touching_other_status_bits() {
        let net = VehicleNetState {
            entity_num: 1100,
            health: 250,
            max_health: 300,
            seat_count: 5,
            cannon_reload_byte: 200,
            top_mg_heat: 17,
            mg_overheated: true,
            ..VehicleNetState::default()
        };
        let mut es = net.to_entity_state(5_000, 0);
        assert!(!decode_entity_vehicle_horn(&es));

        encode_entity_vehicle_horn(&mut es, true);
        let profile = ProtocolProfile::EtGoldNative;
        let mut writer = MsgWriter::new(MAX_MSGLEN);
        write_delta_entity(
            &mut writer,
            &EntityState::default(),
            Some(&es),
            true,
            profile,
        )
        .expect("encode honking vehicle");
        let bytes = writer.into_bytes();
        let mut reader = MsgReader::new(&bytes);
        let num = reader
            .read_bits(profile.entity_num_bits())
            .expect("read native entity num");
        assert_eq!(num, es.number);
        let decoded = read_delta_entity(&mut reader, &EntityState::default(), num, profile)
            .expect("decode honking vehicle");
        assert!(decode_entity_vehicle_horn(&decoded));
        let status = VehicleNetState::from_entity_state(&decoded).expect("vehicle state");
        assert_eq!(status.cannon_reload_byte, 200);
        assert_eq!(status.top_mg_heat, 17);
        assert!(status.mg_overheated);
        assert!(!status.destroyed);

        encode_entity_vehicle_horn(&mut es, false);
        assert!(!decode_entity_vehicle_horn(&es));
        let cleared = VehicleNetState::from_entity_state(&es).expect("vehicle state");
        assert!(cleared.mg_overheated);

        // Only vehicles carry the flag.
        let mut other = EntityState::default();
        encode_entity_vehicle_horn(&mut other, true);
        assert_eq!(other.dmg_flags, 0);
        assert!(!decode_entity_vehicle_horn(&other));
    }
}
