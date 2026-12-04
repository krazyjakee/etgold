use glam::Vec3;

use super::config::{DEFAULT_ACTIVATE_PULSE_TICKS, VEHICLE_TYPE_TRANSPORT_TRUCK};
use crate::protocol::{UserCmd, buttons};
use crate::vehicle::PlayerVehicleSeat;

/// Deterministic scripted movement/combat behavior assigned to a [`super::SwarmClient`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SwarmBehavior {
    /// Walk forward along a lane, reversing heading periodically.
    Patrol,
    /// Run continuously in a smooth circle.
    Circle,
    /// Strafe rapidly left and right while advancing.
    Strafe,
    /// Sprint forward with periodic jumps.
    Jump,
    /// Sweep aim and fire periodic primary-attack bursts.
    Fire,
    /// Seek nearby vehicles with `+activate` and operate driver, top-MG, or passenger seats.
    VehicleCrew,
}

impl SwarmBehavior {
    /// All classic infantry scripted behaviors in round-robin assignment order.
    pub const ALL: [Self; 5] = [
        Self::Patrol,
        Self::Circle,
        Self::Strafe,
        Self::Jump,
        Self::Fire,
    ];

    /// Assign a deterministic infantry behavior from a zero-based client index.
    #[must_use]
    pub const fn from_index(index: usize) -> Self {
        Self::ALL[index % Self::ALL.len()]
    }
}

/// Crew role derived from a seated client's [`PlayerVehicleSeat`] and observed vehicle archetype.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SwarmVehicleRole {
    /// Seat `0`: hull driver (and main-cannon gunner on Tank).
    Driver,
    /// Seat `1` on a Tank (`vehicle_type_id == 1`): roof-mounted MG gunner.
    TopMgGunner,
    /// Rear-bed passenger (`seat_index >= 1` on Transport Truck, or `seat_index >= 2`).
    Passenger,
}

impl SwarmVehicleRole {
    /// Resolve crew role from `seat_index` and optional observed `vehicle_type_id`
    /// (`1 = Tank`, `2 = TransportTruck`).
    ///
    /// When the vehicle archetype is unknown (`None`), seat `0` acts as [`Self::Driver`],
    /// seat `1` acts as [`Self::TopMgGunner`], and seats `2..` act as [`Self::Passenger`].
    #[must_use]
    pub const fn from_seat(seat_index: u8, vehicle_type_id: Option<u8>) -> Self {
        match seat_index {
            0 => Self::Driver,
            1 => match vehicle_type_id {
                Some(VEHICLE_TYPE_TRANSPORT_TRUCK) => Self::Passenger,
                _ => Self::TopMgGunner,
            },
            _ => Self::Passenger,
        }
    }
}

/// Snapshot-derived vehicle state fed into [`generate_vehicle_usercmd`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SwarmVehicleContext {
    /// Current seat occupied by this client, if seated (`None` while on foot).
    pub seat: Option<PlayerVehicleSeat>,
    /// Observed archetype ID of the occupied vehicle (`1 = Tank`, `2 = TransportTruck`).
    pub vehicle_type_id: Option<u8>,
    /// Latest observed client world origin (Z-up Quake units).
    pub player_origin: Option<Vec3>,
    /// World origin (Z-up Quake units) of the target vehicle or arena waypoint when unseated.
    pub target_origin: Option<Vec3>,
    /// Interval in ticks between single-tick [`buttons::BUTTON_ACTIVATE`] boarding pulses (`>= 1`).
    pub activate_pulse_ticks: u64,
}

/// Deterministic splitmix64 mixing function for reproducible scripted inputs.
const fn splitmix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Generate a deterministic vehicle-crew [`UserCmd`] for `client_index` at simulation `tick`.
///
/// - When `ctx.seat` is `None`, the client sprints toward `ctx.target_origin` (or patrols if no
///   target is known) and emits single-tick [`buttons::BUTTON_ACTIVATE`] boarding pulses every
///   `ctx.activate_pulse_ticks.max(1)` ticks.
/// - When seated as [`SwarmVehicleRole::Driver`], the client produces smooth throttle, steering,
///   and turret-aim inputs and fires the main cannon ([`buttons::BUTTON_ATTACK`]) on tanks.
/// - When seated as [`SwarmVehicleRole::TopMgGunner`], the client sweeps roof-MG aim angles and
///   burst-fires [`buttons::BUTTON_ATTACK`] with cooling pauses.
/// - When seated as [`SwarmVehicleRole::Passenger`], the client looks around from the rear bed
///   and burst-fires its personal weapon ([`buttons::BUTTON_ATTACK`]).
#[must_use]
pub fn generate_vehicle_usercmd(
    ctx: &SwarmVehicleContext,
    client_index: usize,
    tick: u64,
    server_time: i32,
    seed: u64,
) -> UserCmd {
    let client_mix = splitmix64(seed ^ (client_index as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let tick_mix = splitmix64(client_mix ^ tick);
    let base_yaw = ((client_mix & 0xFFFF) as f32 / 65536.0) * 360.0;
    let phase = (client_mix >> 16) % 32;
    let t = tick.wrapping_add(phase);

    let mut cmd = UserCmd {
        server_time,
        weapon: 3,
        ..UserCmd::default()
    };

    let (pitch, yaw) = match ctx.seat {
        None => {
            cmd.forward_move = 127;
            cmd.buttons |= buttons::BUTTON_SPRINT;
            let pulse_period = ctx.activate_pulse_ticks.max(1);
            if t.is_multiple_of(pulse_period) {
                cmd.buttons |= buttons::BUTTON_ACTIVATE;
            }
            let nav_yaw = match (ctx.player_origin, ctx.target_origin) {
                (Some(pos), Some(target)) => {
                    let dx = target.x - pos.x;
                    let dy = target.y - pos.y;
                    if dx * dx + dy * dy > 1.0 {
                        Some(dy.atan2(dx).to_degrees().rem_euclid(360.0))
                    } else {
                        None
                    }
                }
                (None, Some(target)) => {
                    if target.x * target.x + target.y * target.y > 1.0 {
                        Some(target.y.atan2(target.x).to_degrees().rem_euclid(360.0))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            if let Some(yaw) = nav_yaw {
                (0.0, yaw)
            } else {
                cmd.right_move = if (t / 24).is_multiple_of(2) { 32 } else { -32 };
                let yaw = (base_yaw + (t as f32) * 4.5).rem_euclid(360.0);
                (0.0, yaw)
            }
        }
        Some(seat) => match SwarmVehicleRole::from_seat(seat.seat_index, ctx.vehicle_type_id) {
            SwarmVehicleRole::Driver => {
                let throttle = 48.0 + 79.0 * ((t as f32) * 0.06).sin();
                cmd.forward_move = throttle.round().clamp(-127.0, 127.0) as i8;
                let steer = ((t as f32) * 0.10 + (client_index as f32) * 0.7).sin() * 110.0;
                cmd.right_move = steer.round().clamp(-127.0, 127.0) as i8;
                if ctx.vehicle_type_id != Some(VEHICLE_TYPE_TRANSPORT_TRUCK) && (t % 25) < 2 {
                    cmd.buttons |= buttons::BUTTON_ATTACK;
                }
                let yaw = (base_yaw + (t as f32) * 3.0).rem_euclid(360.0);
                let pitch = (((t as f32) * 0.09).sin() * 8.0) - 2.0;
                (pitch, yaw)
            }
            SwarmVehicleRole::TopMgGunner => {
                if (t % 16) < 6 {
                    cmd.buttons |= buttons::BUTTON_ATTACK;
                }
                let yaw = (base_yaw + ((t as f32) * 0.14).sin() * 140.0 + (t as f32) * 2.5)
                    .rem_euclid(360.0);
                let pitch = (((t as f32) * 0.18).cos() * 18.0) - 4.0;
                (pitch, yaw)
            }
            SwarmVehicleRole::Passenger => {
                if (t % 12) < 5 {
                    cmd.buttons |= buttons::BUTTON_ATTACK;
                }
                let sweep = (((t % 30) as f32) - 15.0) * 6.0;
                let yaw = (base_yaw + sweep).rem_euclid(360.0);
                let pitch = (((tick_mix >> 8) & 0x0F) as f32) - 8.0;
                (pitch, yaw)
            }
        },
    };

    cmd.set_view_angles(pitch, yaw, 0.0);
    cmd
}

/// Generate a deterministic scripted [`UserCmd`] for `client_index` at simulation `tick`.
#[must_use]
pub fn generate_scripted_usercmd(
    behavior: SwarmBehavior,
    client_index: usize,
    tick: u64,
    server_time: i32,
    seed: u64,
) -> UserCmd {
    if behavior == SwarmBehavior::VehicleCrew {
        return generate_vehicle_usercmd(
            &SwarmVehicleContext {
                activate_pulse_ticks: DEFAULT_ACTIVATE_PULSE_TICKS,
                ..SwarmVehicleContext::default()
            },
            client_index,
            tick,
            server_time,
            seed,
        );
    }

    let client_mix = splitmix64(seed ^ (client_index as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let tick_mix = splitmix64(client_mix ^ tick);
    let base_yaw = ((client_mix & 0xFFFF) as f32 / 65536.0) * 360.0;
    let phase = (client_mix >> 16) % 32;
    let t = tick.wrapping_add(phase);

    let mut cmd = UserCmd {
        server_time,
        weapon: 3,
        ..UserCmd::default()
    };

    let (pitch, yaw) = match behavior {
        SwarmBehavior::Patrol => {
            cmd.forward_move = 127;
            let yaw = (base_yaw
                + if (t / 40).is_multiple_of(2) {
                    0.0
                } else {
                    180.0
                })
                % 360.0;
            let pitch = (((t % 20) as f32) - 10.0) * 0.5;
            (pitch, yaw)
        }
        SwarmBehavior::Circle => {
            cmd.forward_move = 127;
            cmd.right_move = 64;
            cmd.buttons = buttons::BUTTON_SPRINT;
            let yaw = (base_yaw + (t as f32) * 9.0) % 360.0;
            (0.0, yaw)
        }
        SwarmBehavior::Strafe => {
            cmd.forward_move = 96;
            cmd.right_move = if (t / 8).is_multiple_of(2) { 127 } else { -127 };
            let jitter = ((tick_mix & 0x1F) as f32) - 16.0;
            let yaw = (base_yaw + jitter).rem_euclid(360.0);
            (0.0, yaw)
        }
        SwarmBehavior::Jump => {
            cmd.forward_move = 127;
            cmd.up_move = if (t % 6) < 2 { 127 } else { 0 };
            cmd.buttons = buttons::BUTTON_SPRINT;
            let yaw = (base_yaw + (t as f32) * 3.0) % 360.0;
            (-4.0, yaw)
        }
        SwarmBehavior::Fire => {
            cmd.forward_move = 64;
            cmd.right_move = if (t / 12).is_multiple_of(2) { 64 } else { -64 };
            if (t % 10) < 4 {
                cmd.buttons = buttons::BUTTON_ATTACK;
            }
            let sweep = (((t % 24) as f32) - 12.0) * 2.5;
            let yaw = (base_yaw + sweep).rem_euclid(360.0);
            let pitch = (((tick_mix >> 8) & 0x0F) as f32) - 8.0;
            (pitch, yaw)
        }
        SwarmBehavior::VehicleCrew => unreachable!("handled above"),
    };

    cmd.set_view_angles(pitch, yaw, 0.0);
    cmd
}
