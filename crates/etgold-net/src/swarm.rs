//! Headless multi-client load-test swarm (up to 128 [`NetClient`] instances).
//!
//! This module is gated behind `#[cfg(any(test, feature = "load-test-swarm"))]` and is disabled by
//! default so production/release builds never carry load-testing machinery.

use std::cmp::Ordering;
use std::net::SocketAddr;

use glam::Vec3;
use tracing::debug;

use crate::client::{ClientEvent, ConnectionState, NetClient, NetClientConfig};
use crate::error::NetError;
use crate::oob::build_getchallenge;
use crate::protocol::{
    EntityState, NATIVE_MAX_CLIENTS, PlayerState, ProtocolProfile, UserCmd, buttons,
};
use crate::snapshot::{DownloadMessage, Snapshot};
use crate::systeminfo::{
    ETGOLD_CLIENT_VERSION, ETGOLD_USERINFO_KEY, EtGoldCapabilities, format_etgold_userinfo,
};
use crate::vehicle::{
    ET_VEHICLE, PlayerVehicleSeat, VehicleNetState, WIRE_MAX_VEHICLE_SEATS,
    decode_player_vehicle_seat,
};

/// Upper bound on headless clients in a single [`LoadTestSwarm`] (`128`).
pub const MAX_SWARM_CLIENTS: usize = NATIVE_MAX_CLIENTS;
/// Default tick interval for swarm input generation (`50 ms` = `20 Hz`).
pub const DEFAULT_SWARM_TICK_MS: i32 = 50;
/// Default tick interval between `+activate` boarding pulses (`10` ticks = `500 ms` at `20 Hz`).
pub const DEFAULT_ACTIVATE_PULSE_TICKS: u64 = 10;
/// Wire `VehicleNetState::vehicle_type_id` for a multi-crew Tank (`driver/cannon` + `top MG`).
pub const VEHICLE_TYPE_TANK: u8 = 1;
/// Wire `VehicleNetState::vehicle_type_id` for a Transport Truck (`driver` + `passengers`).
pub const VEHICLE_TYPE_TRANSPORT_TRUCK: u8 = 2;

/// Vehicle boarding, seat-switching, and crew combat configuration for [`LoadTestSwarm`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwarmVehicleConfig {
    /// When `true`, bots use [`SwarmBehavior::VehicleCrew`] to seek vehicles, pulse `+activate`,
    /// and operate driver, top-MG gunner, and passenger seats once seated.
    pub enabled: bool,
    /// Fallback Z-up Quake coordinates (e.g., motor pool or vehicle spawn points) that unseated
    /// bots steer toward when no intact `ET_VEHICLE` entity has been observed in snapshots yet.
    pub vehicle_targets: Vec<[i32; 3]>,
    /// Interval in ticks between single-tick [`buttons::BUTTON_ACTIVATE`] boarding pulses while
    /// unseated (`>= 1`, defaults to [`DEFAULT_ACTIVATE_PULSE_TICKS`]).
    pub activate_pulse_ticks: u64,
    /// Optional periodic seat-switch interval in ticks (`Some(n)` queues `seat <1-based>` every
    /// `n` seated ticks; `None` disables automatic seat switching).
    pub seat_switch_interval_ticks: Option<u64>,
    /// Optional preferred 1-based seat number for `seat <n>` commands (`1..=8`; `None` cycles
    /// through available seats when seat switching triggers).
    pub preferred_seat: Option<u8>,
}

impl Default for SwarmVehicleConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            vehicle_targets: Vec::new(),
            activate_pulse_ticks: DEFAULT_ACTIVATE_PULSE_TICKS,
            seat_switch_interval_ticks: None,
            preferred_seat: None,
        }
    }
}

impl SwarmVehicleConfig {
    /// Enable vehicle crew mode with default boarding cadence and no static waypoints.
    #[must_use]
    pub fn enabled() -> Self {
        Self {
            enabled: true,
            ..Self::default()
        }
    }

    /// Populate static Z-up target waypoints from [`Vec3`] world coordinates.
    #[must_use]
    pub fn with_target_positions(mut self, targets: &[Vec3]) -> Self {
        self.vehicle_targets = targets
            .iter()
            .map(|p| [p.x.round() as i32, p.y.round() as i32, p.z.round() as i32])
            .collect();
        self
    }
}

/// Configuration for a headless [`LoadTestSwarm`] session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwarmConfig {
    /// Number of headless clients to spawn (`1..=128`).
    pub client_count: usize,
    /// Target server UDP address.
    pub server_addr: SocketAddr,
    /// Fixed input tick interval in milliseconds (`>= 1`).
    pub tick_ms: i32,
    /// When `true`, bots use [`ProtocolProfile::EtGoldNative`] and advertise
    /// [`EtGoldCapabilities::NATIVE_PROTOCOL`]; otherwise classic [`ProtocolProfile::EtLegacy`].
    pub etgold_native: bool,
    /// Deterministic PRNG seed governing per-client scripted movement and combat inputs.
    pub seed: u64,
    /// Opt-in drivable multi-crew vehicle participation settings (disabled by default).
    pub vehicle: SwarmVehicleConfig,
}

impl Default for SwarmConfig {
    fn default() -> Self {
        Self {
            client_count: 16,
            server_addr: SocketAddr::from(([127, 0, 0, 1], crate::address::PORT_SERVER)),
            tick_ms: DEFAULT_SWARM_TICK_MS,
            etgold_native: true,
            seed: 0x5EED_CAFE_0000_0051,
            vehicle: SwarmVehicleConfig::default(),
        }
    }
}

impl SwarmConfig {
    /// Validate client count (`1..=MAX_SWARM_CLIENTS`), tick interval (`> 0`), and vehicle crew
    /// settings when enabled.
    pub fn validate(&self) -> Result<(), NetError> {
        if self.client_count == 0 || self.client_count > MAX_SWARM_CLIENTS {
            return Err(NetError::Protocol(format!(
                "swarm client_count {} must be in 1..={MAX_SWARM_CLIENTS}",
                self.client_count
            )));
        }
        if self.tick_ms <= 0 {
            return Err(NetError::Protocol(format!(
                "swarm tick_ms {} must be positive",
                self.tick_ms
            )));
        }
        if self.vehicle.enabled {
            if self.vehicle.activate_pulse_ticks == 0 {
                return Err(NetError::Protocol(
                    "swarm vehicle activate_pulse_ticks must be positive".to_owned(),
                ));
            }
            if self.vehicle.seat_switch_interval_ticks == Some(0) {
                return Err(NetError::Protocol(
                    "swarm vehicle seat_switch_interval_ticks must be positive".to_owned(),
                ));
            }
            if let Some(seat) = self.vehicle.preferred_seat
                && !(1..=WIRE_MAX_VEHICLE_SEATS as u8).contains(&seat)
            {
                return Err(NetError::Protocol(format!(
                    "swarm vehicle preferred_seat {seat} must be in 1..={WIRE_MAX_VEHICLE_SEATS}"
                )));
            }
        }
        Ok(())
    }
}

/// Deterministic scripted movement/combat behavior assigned to a [`SwarmClient`].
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

/// Aggregate telemetry snapshot for a [`LoadTestSwarm`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SwarmStats {
    /// Total headless clients in the swarm.
    pub total_clients: usize,
    /// Clients in [`ConnectionState::Connected`] or later.
    pub connected_clients: usize,
    /// Clients in [`ConnectionState::Active`].
    pub active_clients: usize,
    /// Cumulative valid world snapshots received across all clients.
    pub snapshots_received: u64,
    /// Cumulative estimated bytes transmitted across all clients.
    pub bytes_sent: u64,
    /// Cumulative estimated bytes received across all clients.
    pub bytes_received: u64,
    /// Total simulation ticks executed by the swarm.
    pub ticks_executed: u64,
    /// Cumulative vehicle-crew [`UserCmd`]s generated while seated across all clients.
    pub vehicle_cmds_sent: u64,
    /// Cumulative `+activate` ([`buttons::BUTTON_ACTIVATE`]) boarding pulses sent across bots.
    pub activate_pulses_sent: u64,
    /// Cumulative `seat <n>` reliable commands queued across all clients.
    pub seat_switch_cmds_sent: u64,
    /// Number of swarm clients currently observed seated in a vehicle.
    pub seated_clients_observed: usize,
}

/// Single headless bot managed by [`LoadTestSwarm`].
#[derive(Debug)]
pub struct SwarmClient {
    index: usize,
    behavior: SwarmBehavior,
    seed: u64,
    client: NetClient,
    tick: u64,
    realtime_ms: i32,
    snapshots_received: u64,
    bytes_sent: u64,
    bytes_received: u64,
    vehicle_config: SwarmVehicleConfig,
    current_seat: Option<PlayerVehicleSeat>,
    last_player_origin: Option<Vec3>,
    observed_vehicles: Vec<VehicleNetState>,
    seated_ticks: u64,
    vehicle_cmds_sent: u64,
    activate_pulses_sent: u64,
    seat_switch_cmds_sent: u64,
}

impl SwarmClient {
    /// Spawn a new disconnected headless [`SwarmClient`] bound to an ephemeral UDP port.
    pub fn new(index: usize, config: &SwarmConfig) -> Result<Self, NetError> {
        let mut base = NetClientConfig::default();
        let _ = base
            .userinfo
            .set("name", &format!("SwarmBot{:03}", index + 1));
        // Classic bots model a pre-Native ETGold client and omit `NATIVE_PROTOCOL`.
        let caps = if config.etgold_native {
            EtGoldCapabilities::CLIENT_CAPABILITIES
        } else {
            EtGoldCapabilities::from_bits_retain(
                EtGoldCapabilities::CLIENT_CAPABILITIES.bits()
                    & !EtGoldCapabilities::NATIVE_PROTOCOL.bits(),
            )
        };
        let _ = base.userinfo.set(
            ETGOLD_USERINFO_KEY,
            &format_etgold_userinfo(ETGOLD_CLIENT_VERSION, caps),
        );

        let net_config = NetClientConfig {
            profile: if config.etgold_native {
                ProtocolProfile::EtGoldNative
            } else {
                ProtocolProfile::EtLegacy
            },
            detect_profile: !config.etgold_native,
            qport: 1000u16
                .wrapping_add((config.seed as u16) & 0x7FFF)
                .wrapping_add(index as u16),
            ..base
        };

        let client = NetClient::bind_ephemeral(net_config)?;
        let behavior = if config.vehicle.enabled {
            SwarmBehavior::VehicleCrew
        } else {
            SwarmBehavior::from_index(index)
        };
        Ok(Self {
            index,
            behavior,
            seed: config.seed,
            client,
            tick: 0,
            realtime_ms: 0,
            snapshots_received: 0,
            bytes_sent: 0,
            bytes_received: 0,
            vehicle_config: config.vehicle.clone(),
            current_seat: None,
            last_player_origin: None,
            observed_vehicles: Vec::new(),
            seated_ticks: 0,
            vehicle_cmds_sent: 0,
            activate_pulses_sent: 0,
            seat_switch_cmds_sent: 0,
        })
    }

    /// Zero-based bot index within the swarm.
    #[must_use]
    pub const fn index(&self) -> usize {
        self.index
    }

    /// Assigned deterministic [`SwarmBehavior`].
    #[must_use]
    pub const fn behavior(&self) -> SwarmBehavior {
        self.behavior
    }

    /// Override this bot's assigned [`SwarmBehavior`] (e.g., for mixed infantry + vehicle swarms).
    pub fn set_behavior(&mut self, behavior: SwarmBehavior) {
        self.behavior = behavior;
    }

    /// Current connection lifecycle state.
    #[must_use]
    pub fn state(&self) -> ConnectionState {
        self.client.state()
    }

    /// Returns `true` once the netchan is established (`Connected`, `Primed`, or `Active`).
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.client.state() >= ConnectionState::Connected
    }

    /// Returns `true` when the client has received snapshots and is `Active`.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.client.state() == ConnectionState::Active
    }

    /// Number of valid world snapshots received by this client.
    #[must_use]
    pub const fn snapshots_received(&self) -> u64 {
        self.snapshots_received
    }

    /// Cumulative estimated bytes transmitted by this client.
    #[must_use]
    pub const fn bytes_sent(&self) -> u64 {
        self.bytes_sent
    }

    /// Cumulative estimated bytes received by this client.
    #[must_use]
    pub const fn bytes_received(&self) -> u64 {
        self.bytes_received
    }

    /// Currently observed vehicle seat binding decoded from [`PlayerState`], if seated.
    #[must_use]
    pub const fn current_seat(&self) -> Option<PlayerVehicleSeat> {
        self.current_seat
    }

    /// Returns `true` when the latest observed [`PlayerState`] placed this client in a vehicle.
    #[must_use]
    pub const fn is_seated(&self) -> bool {
        self.current_seat.is_some()
    }

    /// Resolved [`SwarmVehicleRole`] for this client when seated, or `None` while on foot.
    #[must_use]
    pub fn vehicle_role(&self) -> Option<SwarmVehicleRole> {
        let seat = self.current_seat?;
        let vehicle_type_id = self
            .observed_vehicles
            .iter()
            .find(|v| v.entity_num == seat.vehicle_entity_num)
            .map(|v| v.vehicle_type_id);
        Some(SwarmVehicleRole::from_seat(
            seat.seat_index,
            vehicle_type_id,
        ))
    }

    /// Latest decoded [`VehicleNetState`] records observed from world snapshots.
    #[must_use]
    pub fn observed_vehicles(&self) -> &[VehicleNetState] {
        &self.observed_vehicles
    }

    /// Cumulative vehicle-crew [`UserCmd`]s generated while seated.
    #[must_use]
    pub const fn vehicle_cmds_sent(&self) -> u64 {
        self.vehicle_cmds_sent
    }

    /// Cumulative `+activate` ([`buttons::BUTTON_ACTIVATE`]) boarding pulses sent by this client.
    #[must_use]
    pub const fn activate_pulses_sent(&self) -> u64 {
        self.activate_pulses_sent
    }

    /// Cumulative `seat <n>` reliable commands queued by this client.
    #[must_use]
    pub const fn seat_switch_cmds_sent(&self) -> u64 {
        self.seat_switch_cmds_sent
    }

    /// Borrow the underlying [`NetClient`].
    #[must_use]
    pub fn client(&self) -> &NetClient {
        &self.client
    }

    /// Mutably borrow the underlying [`NetClient`].
    pub fn client_mut(&mut self) -> &mut NetClient {
        &mut self.client
    }

    /// Observe an authoritative [`PlayerState`] to track world origin and occupied vehicle seat.
    pub fn observe_player_state(&mut self, ps: &PlayerState) -> Option<PlayerVehicleSeat> {
        let seat = decode_player_vehicle_seat(ps);
        self.last_player_origin = Some(ps.origin);
        if self.current_seat != seat {
            self.seated_ticks = 0;
        }
        self.current_seat = seat;
        seat
    }

    /// Observe raw snapshot [`EntityState`] records, caching all decoded `ET_VEHICLE` entities.
    pub fn observe_entities(&mut self, entities: &[EntityState]) {
        self.observed_vehicles.clear();
        for es in entities {
            if es.e_type == ET_VEHICLE
                && let Some(vehicle) = VehicleNetState::from_entity_state(es)
            {
                self.observed_vehicles.push(vehicle);
            }
        }
    }

    /// Observe decoded [`VehicleNetState`] records directly (useful for in-process harnesses).
    pub fn observe_vehicles(&mut self, vehicles: &[VehicleNetState]) {
        self.observed_vehicles.clear();
        self.observed_vehicles.extend_from_slice(vehicles);
    }

    /// Observe a full world [`Snapshot`], updating both visible vehicles and local seat state.
    pub fn observe_snapshot(&mut self, snap: &Snapshot) -> Option<PlayerVehicleSeat> {
        self.observe_entities(&snap.entities);
        self.observe_player_state(&snap.player_state)
    }

    /// Build the [`SwarmVehicleContext`] used by [`generate_vehicle_usercmd`] on this tick.
    #[must_use]
    pub fn vehicle_context(&self) -> SwarmVehicleContext {
        let vehicle_type_id = self.current_seat.and_then(|seat| {
            self.observed_vehicles
                .iter()
                .find(|v| v.entity_num == seat.vehicle_entity_num)
                .map(|v| v.vehicle_type_id)
        });
        SwarmVehicleContext {
            seat: self.current_seat,
            vehicle_type_id,
            player_origin: self.last_player_origin,
            target_origin: self.nearest_vehicle_origin(),
            activate_pulse_ticks: self.vehicle_config.activate_pulse_ticks.max(1),
        }
    }

    fn nearest_vehicle_origin(&self) -> Option<Vec3> {
        let origin = self.last_player_origin.unwrap_or(Vec3::ZERO);
        let mut best_open: Option<(f32, i32, Vec3)> = None;
        let mut best_intact: Option<(f32, i32, Vec3)> = None;

        for v in &self.observed_vehicles {
            if v.destroyed || !v.origin.is_finite() {
                continue;
            }
            let dist_sq = v.origin.distance_squared(origin);
            if !dist_sq.is_finite() {
                continue;
            }
            let is_better = |cur: Option<(f32, i32, Vec3)>| -> bool {
                match cur {
                    None => true,
                    Some((best_d, best_ent, _)) => match dist_sq.total_cmp(&best_d) {
                        Ordering::Less => true,
                        Ordering::Equal => v.entity_num < best_ent,
                        Ordering::Greater => false,
                    },
                }
            };
            if v.occupied_count() < usize::from(v.seat_count) && is_better(best_open) {
                best_open = Some((dist_sq, v.entity_num, v.origin));
            }
            if is_better(best_intact) {
                best_intact = Some((dist_sq, v.entity_num, v.origin));
            }
        }

        if let Some((_, _, pos)) = best_open.or(best_intact) {
            return Some(pos);
        }

        if !self.vehicle_config.vehicle_targets.is_empty() {
            let idx = (self.index + (self.tick as usize / 80))
                % self.vehicle_config.vehicle_targets.len();
            let target = self.vehicle_config.vehicle_targets[idx];
            return Some(Vec3::new(
                target[0] as f32,
                target[1] as f32,
                target[2] as f32,
            ));
        }

        None
    }

    /// Compute the optional `"seat <N>"` reliable client command to queue on this tick when
    /// seated and seat switching is configured.
    #[must_use]
    pub fn next_seat_switch_command(&self) -> Option<String> {
        let seat = self.current_seat?;
        let interval = self.vehicle_config.seat_switch_interval_ticks?;
        if interval == 0 || self.seated_ticks == 0 || !self.seated_ticks.is_multiple_of(interval) {
            return None;
        }
        if let Some(preferred) = self.vehicle_config.preferred_seat {
            let preferred_idx = preferred.checked_sub(1)?;
            if seat.seat_index == preferred_idx {
                return None;
            }
            return Some(format!("seat {preferred}"));
        }
        let seat_count = self
            .observed_vehicles
            .iter()
            .find(|v| v.entity_num == seat.vehicle_entity_num)
            .map(|v| v.seat_count)
            .filter(|&n| n >= 2)
            .unwrap_or(2);
        let next_seat_1based = ((seat.seat_index + 1) % seat_count) + 1;
        Some(format!("seat {next_seat_1based}"))
    }

    /// Queue a reliable `seat` client command (`"seat <N>"` 1-based when `Some(n)`, or `"seat"`
    /// to cycle seats when `None`) and update vehicle telemetry.
    pub fn queue_seat_command(&mut self, seat_one_based: Option<u8>) -> Result<i32, NetError> {
        let cmd = match seat_one_based {
            Some(n) if (1..=WIRE_MAX_VEHICLE_SEATS as u8).contains(&n) => format!("seat {n}"),
            Some(n) => {
                return Err(NetError::Protocol(format!(
                    "vehicle seat {n} must be in 1..={WIRE_MAX_VEHICLE_SEATS}"
                )));
            }
            None => String::from("seat"),
        };
        let seq = self.client.queue_reliable_command(cmd.as_str())?;
        self.seat_switch_cmds_sent = self.seat_switch_cmds_sent.saturating_add(1);
        self.bytes_sent = self.bytes_sent.saturating_add(cmd.len() as u64 + 6);
        Ok(seq)
    }

    fn record_usercmd_telemetry(&mut self, cmd: &UserCmd) {
        if self.current_seat.is_some() {
            self.vehicle_cmds_sent = self.vehicle_cmds_sent.saturating_add(1);
        }
        if (cmd.buttons & buttons::BUTTON_ACTIVATE) != 0 {
            self.activate_pulses_sent = self.activate_pulses_sent.saturating_add(1);
        }
    }

    /// Begin connecting this headless bot to `server_addr`.
    pub fn connect(&mut self, server_addr: SocketAddr) -> Result<(), NetError> {
        self.client.connect(server_addr)?;
        self.bytes_sent = self
            .bytes_sent
            .saturating_add(build_getchallenge().len() as u64);
        Ok(())
    }

    /// Gracefully disconnect this headless bot.
    pub fn disconnect(&mut self) -> Result<(), NetError> {
        self.client.disconnect()
    }

    /// Preview the next deterministic [`UserCmd`] for this bot at `server_time`.
    #[must_use]
    pub fn next_usercmd(&self, server_time: i32) -> UserCmd {
        if self.behavior == SwarmBehavior::VehicleCrew || self.current_seat.is_some() {
            let ctx = self.vehicle_context();
            generate_vehicle_usercmd(&ctx, self.index, self.tick, server_time, self.seed)
        } else {
            generate_scripted_usercmd(self.behavior, self.index, self.tick, server_time, self.seed)
        }
    }

    /// Generate the next scripted [`UserCmd`], update vehicle/boarding telemetry, and advance
    /// the bot's deterministic simulation tick without performing UDP I/O.
    pub fn next_scripted_tick(&mut self, server_time: i32) -> UserCmd {
        if self.current_seat.is_some() {
            self.seated_ticks = self.seated_ticks.saturating_add(1);
        }
        let cmd = self.next_usercmd(server_time);
        self.record_usercmd_telemetry(&cmd);
        self.tick = self.tick.saturating_add(1);
        cmd
    }

    /// Advance this client by one tick (`tick_ms`): poll incoming packets, update telemetry,
    /// and stream a deterministic scripted [`UserCmd`] when primed or active.
    pub fn step(&mut self, tick_ms: i32) -> Result<Vec<ClientEvent>, NetError> {
        let events = self.client.poll()?;
        for event in &events {
            self.bytes_received = self
                .bytes_received
                .saturating_add(estimate_event_bytes(event));
            match event {
                ClientEvent::Snapshot(snap) if snap.valid => {
                    self.snapshots_received = self.snapshots_received.saturating_add(1);
                    self.observe_snapshot(snap);
                }
                ClientEvent::ChallengeReceived(_) => {
                    // Handshake immediately emits `getinfo` or `connect`.
                    let est = if self.client.config().detect_profile {
                        24
                    } else {
                        self.client.config().userinfo.to_wire_string().len() as u64 + 24
                    };
                    self.bytes_sent = self.bytes_sent.saturating_add(est);
                }
                ClientEvent::ProfileDetected { .. } => {
                    let est = self.client.config().userinfo.to_wire_string().len() as u64 + 24;
                    self.bytes_sent = self.bytes_sent.saturating_add(est);
                }
                _ => {}
            }
        }

        self.realtime_ms = self.realtime_ms.wrapping_add(tick_ms);
        if self.current_seat.is_some() {
            self.seated_ticks = self.seated_ticks.saturating_add(1);
        }

        if self.client.state() >= ConnectionState::Primed {
            let _ = self.client.set_cgame_time(self.realtime_ms, tick_ms, 1.0);
            if let Some(seat_cmd) = self.next_seat_switch_command()
                && self
                    .client
                    .queue_reliable_command(seat_cmd.as_str())
                    .is_ok()
            {
                self.seat_switch_cmds_sent = self.seat_switch_cmds_sent.saturating_add(1);
                self.bytes_sent = self.bytes_sent.saturating_add(seat_cmd.len() as u64 + 6);
            }
            let server_time = self
                .client
                .usercmd_server_time()
                .unwrap_or(self.realtime_ms);
            let cmd = self.next_usercmd(server_time);
            self.record_usercmd_telemetry(&cmd);
            self.client.push_usercmd(cmd);
            self.client.send_packet(false)?;
            // 6-byte Netchan header + 12-byte client header + ~24-byte Huffman usercmd payload.
            self.bytes_sent = self.bytes_sent.saturating_add(42);
        }

        self.tick = self.tick.saturating_add(1);
        Ok(events)
    }
}

/// Orchestrates up to [`MAX_SWARM_CLIENTS`] (`128`) headless [`NetClient`] bots against a server.
#[derive(Debug)]
pub struct LoadTestSwarm {
    config: SwarmConfig,
    clients: Vec<SwarmClient>,
    ticks_executed: u64,
}

impl LoadTestSwarm {
    /// Validate `config` and spawn `config.client_count` headless bots.
    pub fn new(config: SwarmConfig) -> Result<Self, NetError> {
        config.validate()?;
        let mut clients = Vec::with_capacity(config.client_count);
        for index in 0..config.client_count {
            clients.push(SwarmClient::new(index, &config)?);
        }
        Ok(Self {
            config,
            clients,
            ticks_executed: 0,
        })
    }

    /// Initiate connections for all bots in the swarm.
    pub fn connect_all(&mut self) -> Result<(), NetError> {
        let addr = self.config.server_addr;
        for client in &mut self.clients {
            client.connect(addr)?;
        }
        Ok(())
    }

    /// Disconnect all bots in the swarm.
    pub fn disconnect_all(&mut self) {
        for client in &mut self.clients {
            if let Err(err) = client.disconnect() {
                debug!(bot = client.index(), %err, "swarm bot disconnect error");
            }
        }
    }

    /// Execute one simulation tick across all bots and return updated [`SwarmStats`].
    pub fn step_all(&mut self) -> SwarmStats {
        let tick_ms = self.config.tick_ms;
        for client in &mut self.clients {
            if let Err(err) = client.step(tick_ms) {
                debug!(bot = client.index(), %err, "swarm bot step error");
            }
        }
        self.ticks_executed = self.ticks_executed.saturating_add(1);
        self.stats()
    }

    /// Aggregate current telemetry across all bots.
    #[must_use]
    pub fn stats(&self) -> SwarmStats {
        let mut stats = SwarmStats {
            total_clients: self.clients.len(),
            ticks_executed: self.ticks_executed,
            ..SwarmStats::default()
        };
        for client in &self.clients {
            if client.is_connected() {
                stats.connected_clients += 1;
            }
            if client.is_active() {
                stats.active_clients += 1;
            }
            if client.is_seated() {
                stats.seated_clients_observed += 1;
            }
            stats.snapshots_received = stats
                .snapshots_received
                .saturating_add(client.snapshots_received());
            stats.bytes_sent = stats.bytes_sent.saturating_add(client.bytes_sent());
            stats.bytes_received = stats.bytes_received.saturating_add(client.bytes_received());
            stats.vehicle_cmds_sent = stats
                .vehicle_cmds_sent
                .saturating_add(client.vehicle_cmds_sent());
            stats.activate_pulses_sent = stats
                .activate_pulses_sent
                .saturating_add(client.activate_pulses_sent());
            stats.seat_switch_cmds_sent = stats
                .seat_switch_cmds_sent
                .saturating_add(client.seat_switch_cmds_sent());
        }
        stats
    }

    /// Borrow the swarm configuration.
    #[must_use]
    pub fn config(&self) -> &SwarmConfig {
        &self.config
    }

    /// Borrow all managed bots.
    #[must_use]
    pub fn clients(&self) -> &[SwarmClient] {
        &self.clients
    }

    /// Mutably borrow all managed bots.
    pub fn clients_mut(&mut self) -> &mut [SwarmClient] {
        &mut self.clients
    }
}

fn estimate_event_bytes(event: &ClientEvent) -> u64 {
    match event {
        ClientEvent::Gamestate(gs) => {
            let cs_bytes: usize = gs.configstrings.values().map(String::len).sum();
            (cs_bytes + gs.baselines.len() * 64 + 16) as u64
        }
        ClientEvent::Snapshot(snap) => {
            (snap.area_mask.len() + 64 + snap.entities.len() * 32) as u64
        }
        ClientEvent::ServerCommand { command, .. } => (command.len() + 6) as u64,
        ClientEvent::Download(DownloadMessage::Block(block)) => (block.data.len() + 8) as u64,
        ClientEvent::Download(DownloadMessage::WwwRedirect { url, .. }) => (url.len() + 12) as u64,
        ClientEvent::Download(DownloadMessage::Error(msg)) => (msg.len() + 8) as u64,
        ClientEvent::Print { message, .. } => (message.len() + 10) as u64,
        ClientEvent::ChallengeReceived(_) => 24,
        ClientEvent::ProfileDetected { agent, .. } => (agent.string.len() + 32) as u64,
        ClientEvent::Oob(_) => 32,
        ClientEvent::StateChanged { .. }
        | ClientEvent::Redirect(_)
        | ClientEvent::Disconnected(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::msg::short2angle;
    use crate::systeminfo::parse_userinfo_etgold;
    use crate::vehicle::encode_player_vehicle_seat;

    fn angular_diff_deg(a: f32, b: f32) -> f32 {
        ((a - b + 540.0).rem_euclid(360.0) - 180.0).abs()
    }

    fn cmd_yaw_deg(cmd: &UserCmd) -> f32 {
        short2angle(cmd.angles[1] as i16).rem_euclid(360.0)
    }

    fn cmd_pitch_deg(cmd: &UserCmd) -> f32 {
        short2angle(cmd.angles[0] as i16)
    }

    #[test]
    fn swarm_config_validation_supports_up_to_128_clients() {
        let base = SwarmConfig::default();
        assert!(base.validate().is_ok());

        for count in [1usize, 64, 128] {
            let cfg = SwarmConfig {
                client_count: count,
                ..base.clone()
            };
            assert!(cfg.validate().is_ok(), "client_count={count}");
        }

        for bad_count in [0usize, 129, 256] {
            let cfg = SwarmConfig {
                client_count: bad_count,
                ..base.clone()
            };
            assert!(
                matches!(cfg.validate(), Err(NetError::Protocol(_))),
                "bad client_count={bad_count}"
            );
        }

        for bad_tick in [0, -1, -50] {
            let cfg = SwarmConfig {
                tick_ms: bad_tick,
                ..base.clone()
            };
            assert!(
                matches!(cfg.validate(), Err(NetError::Protocol(_))),
                "bad tick_ms={bad_tick}"
            );
        }
    }

    #[test]
    fn vehicle_config_validation_rejects_invalid_settings() {
        let base = SwarmConfig {
            vehicle: SwarmVehicleConfig::enabled(),
            ..SwarmConfig::default()
        };
        assert!(base.validate().is_ok());

        let zero_pulse = SwarmConfig {
            vehicle: SwarmVehicleConfig {
                activate_pulse_ticks: 0,
                ..SwarmVehicleConfig::enabled()
            },
            ..base.clone()
        };
        assert!(matches!(zero_pulse.validate(), Err(NetError::Protocol(_))));

        let zero_switch = SwarmConfig {
            vehicle: SwarmVehicleConfig {
                seat_switch_interval_ticks: Some(0),
                ..SwarmVehicleConfig::enabled()
            },
            ..base.clone()
        };
        assert!(matches!(zero_switch.validate(), Err(NetError::Protocol(_))));

        for bad_seat in [0u8, (WIRE_MAX_VEHICLE_SEATS as u8) + 1] {
            let cfg = SwarmConfig {
                vehicle: SwarmVehicleConfig {
                    preferred_seat: Some(bad_seat),
                    ..SwarmVehicleConfig::enabled()
                },
                ..base.clone()
            };
            assert!(
                matches!(cfg.validate(), Err(NetError::Protocol(_))),
                "bad preferred_seat={bad_seat}"
            );
        }
    }

    #[test]
    fn scripted_usercmd_is_deterministic_and_covers_all_behaviors() {
        let seed = 0xDEAD_BEEF_1234_5678;
        let mut saw_jump = false;
        let mut saw_attack = false;
        let mut saw_strafe_left = false;
        let mut saw_strafe_right = false;

        for (idx, behavior) in SwarmBehavior::ALL.iter().copied().enumerate() {
            assert_eq!(SwarmBehavior::from_index(idx), behavior);
            for tick in 0..80u64 {
                let server_time = (tick as i32) * 50;
                let a = generate_scripted_usercmd(behavior, idx, tick, server_time, seed);
                let b = generate_scripted_usercmd(behavior, idx, tick, server_time, seed);
                assert_eq!(
                    a, b,
                    "non-deterministic command for {behavior:?} tick {tick}"
                );
                assert_eq!(a.server_time, server_time);
                assert!((-127..=127).contains(&a.forward_move));
                assert!((-127..=127).contains(&a.right_move));
                assert!((-127..=127).contains(&a.up_move));
                assert!((0..=65535).contains(&a.angles[0]));
                assert!((0..=65535).contains(&a.angles[1]));
                assert!((0..=65535).contains(&a.angles[2]));

                if a.up_move > 0 {
                    saw_jump = true;
                }
                if (a.buttons & buttons::BUTTON_ATTACK) != 0 {
                    saw_attack = true;
                }
                if a.right_move < 0 {
                    saw_strafe_left = true;
                }
                if a.right_move > 0 {
                    saw_strafe_right = true;
                }
            }
        }

        assert!(saw_jump);
        assert!(saw_attack);
        assert!(saw_strafe_left);
        assert!(saw_strafe_right);

        // Different clients produce distinct trajectories.
        let c0 = generate_scripted_usercmd(SwarmBehavior::Circle, 0, 5, 250, seed);
        let c1 = generate_scripted_usercmd(SwarmBehavior::Circle, 1, 5, 250, seed);
        assert_ne!(c0.angles, c1.angles);
    }

    #[test]
    fn load_test_swarm_spawns_native_and_classic_bots_and_steps() {
        let cfg = SwarmConfig {
            client_count: 5,
            server_addr: SocketAddr::from(([127, 0, 0, 1], 27960)),
            tick_ms: 50,
            etgold_native: true,
            seed: 42,
            ..SwarmConfig::default()
        };
        let mut swarm = LoadTestSwarm::new(cfg).unwrap();
        assert_eq!(swarm.clients().len(), 5);

        let mut qports = HashSet::new();
        for (i, bot) in swarm.clients().iter().enumerate() {
            assert_eq!(bot.index(), i);
            assert_eq!(bot.behavior(), SwarmBehavior::from_index(i));
            assert_eq!(bot.client().config().profile, ProtocolProfile::EtGoldNative);
            assert!(!bot.client().config().detect_profile);
            assert!(qports.insert(bot.client().config().qport));
            let etgold = parse_userinfo_etgold(&bot.client().config().userinfo).unwrap();
            assert!(
                etgold
                    .capabilities
                    .contains(EtGoldCapabilities::NATIVE_PROTOCOL)
            );
        }

        let stats = swarm.step_all();
        assert_eq!(stats.total_clients, 5);
        assert_eq!(stats.connected_clients, 0);
        assert_eq!(stats.active_clients, 0);
        assert_eq!(stats.ticks_executed, 1);
        assert_eq!(stats.seated_clients_observed, 0);
        assert_eq!(stats.vehicle_cmds_sent, 0);
        assert_eq!(stats.activate_pulses_sent, 0);

        // Classic mode configures EtLegacy and omits NATIVE_PROTOCOL.
        let classic = LoadTestSwarm::new(SwarmConfig {
            client_count: 2,
            etgold_native: false,
            ..SwarmConfig::default()
        })
        .unwrap();
        assert_eq!(
            classic.clients()[0].client().config().profile,
            ProtocolProfile::EtLegacy
        );
        let etgold =
            parse_userinfo_etgold(&classic.clients()[0].client().config().userinfo).unwrap();
        assert!(
            !etgold
                .capabilities
                .contains(EtGoldCapabilities::NATIVE_PROTOCOL)
        );
    }

    #[test]
    fn unseated_vehicle_crew_steers_toward_target_and_pulses_activate() {
        let seed = 0x1234_5678_9ABC_DEF0;
        let ctx = SwarmVehicleContext {
            seat: None,
            vehicle_type_id: None,
            player_origin: Some(Vec3::new(0.0, 0.0, 16.0)),
            target_origin: Some(Vec3::new(0.0, 500.0, 16.0)),
            activate_pulse_ticks: 8,
        };

        let mut pulse_ticks = Vec::new();
        for tick in 0..40u64 {
            let cmd = generate_vehicle_usercmd(&ctx, 2, tick, (tick as i32) * 50, seed);
            assert_eq!(cmd.forward_move, 127);
            assert_ne!(cmd.buttons & buttons::BUTTON_SPRINT, 0);
            assert_eq!(cmd.buttons & buttons::BUTTON_ATTACK, 0);
            assert!(
                angular_diff_deg(cmd_yaw_deg(&cmd), 90.0) < 0.1,
                "expected yaw toward +Y target, got {}",
                cmd_yaw_deg(&cmd)
            );
            if (cmd.buttons & buttons::BUTTON_ACTIVATE) != 0 {
                pulse_ticks.push(tick);
            }
        }

        assert_eq!(pulse_ticks.len(), 5);
        for pair in pulse_ticks.windows(2) {
            assert_eq!(pair[1] - pair[0], 8);
        }

        // Verify SwarmClient prefers an intact vehicle with an open seat over a closer wreck.
        let cfg = SwarmConfig {
            client_count: 1,
            vehicle: SwarmVehicleConfig::enabled()
                .with_target_positions(&[Vec3::new(-900.0, 0.0, 16.0)]),
            ..SwarmConfig::default()
        };
        let mut bot = SwarmClient::new(0, &cfg).unwrap();
        assert_eq!(bot.behavior(), SwarmBehavior::VehicleCrew);
        bot.observe_player_state(&PlayerState {
            origin: Vec3::new(0.0, 0.0, 16.0),
            ..PlayerState::default()
        });
        let wreck = VehicleNetState {
            entity_num: 200,
            vehicle_type_id: VEHICLE_TYPE_TANK,
            origin: Vec3::new(100.0, 0.0, 16.0),
            health: 0,
            max_health: 500,
            seat_count: 2,
            destroyed: true,
            ..VehicleNetState::default()
        };
        let intact_open = VehicleNetState {
            entity_num: 201,
            vehicle_type_id: VEHICLE_TYPE_TANK,
            origin: Vec3::new(-300.0, 0.0, 16.0),
            health: 500,
            max_health: 500,
            seat_count: 2,
            destroyed: false,
            ..VehicleNetState::default()
        };
        bot.observe_vehicles(&[wreck, intact_open]);
        let cmd = bot.next_usercmd(100);
        assert!(
            angular_diff_deg(cmd_yaw_deg(&cmd), 180.0) < 0.1,
            "expected bot to steer toward intact -X vehicle, got {}",
            cmd_yaw_deg(&cmd)
        );
    }

    #[test]
    fn seated_driver_generates_smooth_throttle_steer_turret_aim_and_cannon_fire() {
        let seed = 0xCAFE_BABE_0000_0058;
        let tank_ctx = SwarmVehicleContext {
            seat: Some(PlayerVehicleSeat {
                vehicle_entity_num: 300,
                seat_index: 0,
            }),
            vehicle_type_id: Some(VEHICLE_TYPE_TANK),
            activate_pulse_ticks: DEFAULT_ACTIVATE_PULSE_TICKS,
            ..SwarmVehicleContext::default()
        };

        let mut prev: Option<UserCmd> = None;
        let mut saw_positive_throttle = false;
        let mut saw_left_steer = false;
        let mut saw_right_steer = false;
        let mut cannon_fires = 0usize;

        for tick in 0..120u64 {
            let cmd = generate_vehicle_usercmd(&tank_ctx, 0, tick, (tick as i32) * 50, seed);
            assert_eq!(
                cmd.buttons & buttons::BUTTON_ACTIVATE,
                0,
                "seated driver must not pulse +activate"
            );
            assert!((-127..=127).contains(&cmd.forward_move));
            assert!((-127..=127).contains(&cmd.right_move));
            assert!(cmd_pitch_deg(&cmd) >= -11.0 && cmd_pitch_deg(&cmd) <= 7.0);

            if cmd.forward_move > 90 {
                saw_positive_throttle = true;
            }
            if cmd.right_move < -50 {
                saw_left_steer = true;
            }
            if cmd.right_move > 50 {
                saw_right_steer = true;
            }
            if (cmd.buttons & buttons::BUTTON_ATTACK) != 0 {
                cannon_fires += 1;
            }

            if let Some(last) = prev {
                let throttle_delta = cmd.forward_move.abs_diff(last.forward_move);
                let steer_delta = cmd.right_move.abs_diff(last.right_move);
                let yaw_delta = angular_diff_deg(cmd_yaw_deg(&cmd), cmd_yaw_deg(&last));
                assert!(
                    throttle_delta <= 8,
                    "abrupt throttle jump {throttle_delta} at tick {tick}"
                );
                assert!(
                    steer_delta <= 14,
                    "abrupt steering jump {steer_delta} at tick {tick}"
                );
                assert!(
                    (yaw_delta - 3.0).abs() < 0.25,
                    "expected smooth 3 deg/tick turret traverse, got {yaw_delta}"
                );
            }
            prev = Some(cmd);
        }

        assert!(saw_positive_throttle);
        assert!(saw_left_steer);
        assert!(saw_right_steer);
        assert!(cannon_fires > 0 && cannon_fires < 20);

        // Transport truck drivers drive/steer smoothly without firing a non-existent cannon.
        let truck_ctx = SwarmVehicleContext {
            vehicle_type_id: Some(VEHICLE_TYPE_TRANSPORT_TRUCK),
            ..tank_ctx
        };
        for tick in 0..60u64 {
            let cmd = generate_vehicle_usercmd(&truck_ctx, 0, tick, (tick as i32) * 50, seed);
            assert_eq!(cmd.buttons & buttons::BUTTON_ATTACK, 0);
            assert_eq!(cmd.buttons & buttons::BUTTON_ACTIVATE, 0);
        }
    }

    #[test]
    fn seated_top_mg_gunner_sweeps_aim_and_burst_fires() {
        let seed = 0x5858_5858_AAAA_BBBB;
        let ctx = SwarmVehicleContext {
            seat: Some(PlayerVehicleSeat {
                vehicle_entity_num: 300,
                seat_index: 1,
            }),
            vehicle_type_id: Some(VEHICLE_TYPE_TANK),
            activate_pulse_ticks: DEFAULT_ACTIVATE_PULSE_TICKS,
            ..SwarmVehicleContext::default()
        };

        let mut fire_ticks = 0usize;
        let mut cool_ticks = 0usize;
        let mut min_pitch = f32::INFINITY;
        let mut max_pitch = f32::NEG_INFINITY;
        let mut distinct_yaw_buckets = HashSet::new();

        for tick in 0..96u64 {
            let cmd = generate_vehicle_usercmd(&ctx, 1, tick, (tick as i32) * 50, seed);
            assert_eq!(cmd.forward_move, 0);
            assert_eq!(cmd.right_move, 0);
            assert_eq!(cmd.up_move, 0);
            assert_eq!(cmd.buttons & buttons::BUTTON_ACTIVATE, 0);

            if (cmd.buttons & buttons::BUTTON_ATTACK) != 0 {
                fire_ticks += 1;
            } else {
                cool_ticks += 1;
            }
            let pitch = cmd_pitch_deg(&cmd);
            min_pitch = min_pitch.min(pitch);
            max_pitch = max_pitch.max(pitch);
            distinct_yaw_buckets.insert((cmd_yaw_deg(&cmd) / 30.0).floor() as i32);
        }

        // 6-on / 10-off burst cadence over 96 ticks = 36 fire ticks, 60 cooling ticks.
        assert_eq!(fire_ticks, 36);
        assert_eq!(cool_ticks, 60);
        assert!(
            max_pitch - min_pitch > 25.0,
            "expected vertical MG aim sweep"
        );
        assert!(
            distinct_yaw_buckets.len() >= 6,
            "expected wide horizontal MG aim sweep, got {} buckets",
            distinct_yaw_buckets.len()
        );
    }

    #[test]
    fn seated_rear_bed_passenger_fires_personal_weapon() {
        let seed = 0x7777_8888_9999_0001;
        let truck_passenger_ctx = SwarmVehicleContext {
            seat: Some(PlayerVehicleSeat {
                vehicle_entity_num: 310,
                seat_index: 1,
            }),
            vehicle_type_id: Some(VEHICLE_TYPE_TRANSPORT_TRUCK),
            activate_pulse_ticks: DEFAULT_ACTIVATE_PULSE_TICKS,
            ..SwarmVehicleContext::default()
        };
        assert_eq!(
            SwarmVehicleRole::from_seat(1, Some(VEHICLE_TYPE_TRANSPORT_TRUCK)),
            SwarmVehicleRole::Passenger
        );
        assert_eq!(
            SwarmVehicleRole::from_seat(2, None),
            SwarmVehicleRole::Passenger
        );

        let mut fire_ticks = 0usize;
        let mut distinct_yaws = HashSet::new();
        for tick in 0..48u64 {
            let cmd =
                generate_vehicle_usercmd(&truck_passenger_ctx, 3, tick, (tick as i32) * 50, seed);
            assert_eq!(cmd.forward_move, 0);
            assert_eq!(cmd.right_move, 0);
            assert_eq!(cmd.up_move, 0);
            assert_eq!(cmd.weapon, 3);
            assert_eq!(cmd.buttons & buttons::BUTTON_ACTIVATE, 0);
            if (cmd.buttons & buttons::BUTTON_ATTACK) != 0 {
                fire_ticks += 1;
            }
            distinct_yaws.insert(cmd.angles[1]);
        }

        assert_eq!(fire_ticks, 20);
        assert!(distinct_yaws.len() >= 15);
    }

    #[test]
    fn seat_observation_from_player_state_and_snapshot_updates_telemetry() {
        let cfg = SwarmConfig {
            client_count: 3,
            vehicle: SwarmVehicleConfig {
                enabled: true,
                activate_pulse_ticks: 5,
                seat_switch_interval_ticks: Some(4),
                preferred_seat: Some(2),
                vehicle_targets: vec![[400, 0, 16]],
            },
            ..SwarmConfig::default()
        };
        let mut swarm = LoadTestSwarm::new(cfg).unwrap();
        assert_eq!(swarm.stats().seated_clients_observed, 0);

        // Unseated ticks emit periodic +activate boarding pulses and zero vehicle_cmds_sent.
        for tick in 0..10i32 {
            for bot in swarm.clients_mut() {
                let _ = bot.next_scripted_tick(tick * 50);
            }
        }
        let pre_stats = swarm.stats();
        assert_eq!(pre_stats.seated_clients_observed, 0);
        assert_eq!(pre_stats.vehicle_cmds_sent, 0);
        assert_eq!(pre_stats.activate_pulses_sent, 6);

        // Bot 0 boards Tank seat 0 (Driver) via Snapshot; Bot 1 boards Truck seat 1 (Passenger).
        let tank = VehicleNetState {
            entity_num: 400,
            vehicle_type_id: VEHICLE_TYPE_TANK,
            origin: Vec3::new(400.0, 0.0, 16.0),
            health: 500,
            max_health: 500,
            seat_count: 2,
            ..VehicleNetState::default()
        };
        let truck = VehicleNetState {
            entity_num: 401,
            vehicle_type_id: VEHICLE_TYPE_TRANSPORT_TRUCK,
            origin: Vec3::new(-400.0, 0.0, 16.0),
            health: 300,
            max_health: 300,
            seat_count: 6,
            ..VehicleNetState::default()
        };
        let mut ps_driver = PlayerState {
            origin: tank.origin,
            ..PlayerState::default()
        };
        let driver_seat = PlayerVehicleSeat {
            vehicle_entity_num: 400,
            seat_index: 0,
        };
        encode_player_vehicle_seat(&mut ps_driver, Some(driver_seat));
        let snap = Snapshot {
            server_time: 1000,
            player_state: ps_driver,
            entities: vec![
                tank.to_entity_state(1000, 0),
                truck.to_entity_state(1000, 0),
            ],
            valid: true,
            ..Snapshot::default()
        };
        assert_eq!(
            swarm.clients_mut()[0].observe_snapshot(&snap),
            Some(driver_seat)
        );
        assert_eq!(
            swarm.clients()[0].vehicle_role(),
            Some(SwarmVehicleRole::Driver)
        );
        assert_eq!(swarm.clients()[0].observed_vehicles().len(), 2);

        let mut ps_passenger = PlayerState {
            origin: truck.origin,
            ..PlayerState::default()
        };
        let passenger_seat = PlayerVehicleSeat {
            vehicle_entity_num: 401,
            seat_index: 1,
        };
        encode_player_vehicle_seat(&mut ps_passenger, Some(passenger_seat));
        swarm.clients_mut()[1].observe_vehicles(&[tank, truck]);
        assert_eq!(
            swarm.clients_mut()[1].observe_player_state(&ps_passenger),
            Some(passenger_seat)
        );
        assert_eq!(
            swarm.clients()[1].vehicle_role(),
            Some(SwarmVehicleRole::Passenger)
        );

        assert_eq!(swarm.stats().seated_clients_observed, 2);

        // Advance seated bots 4 ticks -> seat_switch_interval_ticks triggers `"seat 2"` for Bot 0,
        // while Bot 1 is already in seat index 1 (1-based seat 2) so it stays put.
        for tick in 10..14i32 {
            let _ = swarm.clients_mut()[0].next_scripted_tick(tick * 50);
            let _ = swarm.clients_mut()[1].next_scripted_tick(tick * 50);
        }
        assert_eq!(
            swarm.clients()[0].next_seat_switch_command().as_deref(),
            Some("seat 2")
        );
        assert_eq!(swarm.clients()[1].next_seat_switch_command(), None);

        assert!(swarm.clients_mut()[0].queue_seat_command(Some(2)).is_ok());
        assert!(matches!(
            swarm.clients_mut()[0].queue_seat_command(Some(0)),
            Err(NetError::Protocol(_))
        ));

        let mid_stats = swarm.stats();
        assert_eq!(mid_stats.vehicle_cmds_sent, 8);
        assert_eq!(mid_stats.seat_switch_cmds_sent, 1);

        // Exiting the vehicle clears seat observation and decrements seated_clients_observed.
        let mut ps_exit = PlayerState::default();
        encode_player_vehicle_seat(&mut ps_exit, None);
        assert_eq!(swarm.clients_mut()[0].observe_player_state(&ps_exit), None);
        assert!(!swarm.clients()[0].is_seated());
        assert_eq!(swarm.stats().seated_clients_observed, 1);
    }

    #[test]
    fn vehicle_crew_seeded_replay_is_deterministic() {
        let make_swarm = |seed: u64| {
            LoadTestSwarm::new(SwarmConfig {
                client_count: 4,
                seed,
                vehicle: SwarmVehicleConfig::enabled()
                    .with_target_positions(&[Vec3::new(500.0, -200.0, 16.0)]),
                ..SwarmConfig::default()
            })
            .unwrap()
        };

        let run_trace = |swarm: &mut LoadTestSwarm| -> (Vec<UserCmd>, SwarmStats) {
            let tank = VehicleNetState {
                entity_num: 500,
                vehicle_type_id: VEHICLE_TYPE_TANK,
                origin: Vec3::new(500.0, -200.0, 16.0),
                health: 500,
                max_health: 500,
                seat_count: 2,
                ..VehicleNetState::default()
            };
            let truck = VehicleNetState {
                entity_num: 501,
                vehicle_type_id: VEHICLE_TYPE_TRANSPORT_TRUCK,
                origin: Vec3::new(-500.0, 200.0, 16.0),
                health: 300,
                max_health: 300,
                seat_count: 6,
                ..VehicleNetState::default()
            };
            let mut cmds = Vec::new();
            for tick in 0..30i32 {
                if tick == 10 {
                    // Seat bots: Driver, Top MG Gunner, Truck Passenger; leave bot 3 on foot.
                    let seats = [
                        Some(PlayerVehicleSeat {
                            vehicle_entity_num: 500,
                            seat_index: 0,
                        }),
                        Some(PlayerVehicleSeat {
                            vehicle_entity_num: 500,
                            seat_index: 1,
                        }),
                        Some(PlayerVehicleSeat {
                            vehicle_entity_num: 501,
                            seat_index: 1,
                        }),
                        None,
                    ];
                    for (bot, seat) in swarm.clients_mut().iter_mut().zip(seats) {
                        bot.observe_vehicles(&[tank, truck]);
                        let mut ps = PlayerState {
                            origin: Vec3::new(100.0, 50.0, 16.0),
                            ..PlayerState::default()
                        };
                        encode_player_vehicle_seat(&mut ps, seat);
                        bot.observe_player_state(&ps);
                    }
                }
                for bot in swarm.clients_mut() {
                    cmds.push(bot.next_scripted_tick(tick * 50));
                }
            }
            (cmds, swarm.stats())
        };

        let mut swarm_a = make_swarm(0xABCD_EF01_2345_6789);
        let mut swarm_b = make_swarm(0xABCD_EF01_2345_6789);
        let mut swarm_c = make_swarm(0x0000_0000_0000_0001);

        let (cmds_a, stats_a) = run_trace(&mut swarm_a);
        let (cmds_b, stats_b) = run_trace(&mut swarm_b);
        let (cmds_c, _stats_c) = run_trace(&mut swarm_c);

        assert_eq!(cmds_a, cmds_b);
        assert_eq!(stats_a, stats_b);
        assert_eq!(stats_a.seated_clients_observed, 3);
        assert_eq!(stats_a.vehicle_cmds_sent, 60);
        assert!(stats_a.activate_pulses_sent > 0);
        assert_ne!(cmds_a, cmds_c);
    }
}
