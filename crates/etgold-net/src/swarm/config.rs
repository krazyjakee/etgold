use std::net::SocketAddr;

use glam::Vec3;

use crate::error::NetError;
use crate::protocol::NATIVE_MAX_CLIENTS;
use crate::vehicle::WIRE_MAX_VEHICLE_SEATS;

/// Upper bound on headless clients in a single [`super::LoadTestSwarm`] (`128`).
pub const MAX_SWARM_CLIENTS: usize = NATIVE_MAX_CLIENTS;
/// Default tick interval for swarm input generation (`50 ms` = `20 Hz`).
pub const DEFAULT_SWARM_TICK_MS: i32 = 50;
/// Default tick interval between `+activate` boarding pulses (`10` ticks = `500 ms` at `20 Hz`).
pub const DEFAULT_ACTIVATE_PULSE_TICKS: u64 = 10;
/// Wire `VehicleNetState::vehicle_type_id` for a multi-crew Tank (`driver/cannon` + `top MG`).
pub const VEHICLE_TYPE_TANK: u8 = 1;
/// Wire `VehicleNetState::vehicle_type_id` for a Transport Truck (`driver` + `passengers`).
pub const VEHICLE_TYPE_TRANSPORT_TRUCK: u8 = 2;

/// Vehicle boarding, seat-switching, and crew combat configuration for [`super::LoadTestSwarm`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwarmVehicleConfig {
    /// When `true`, bots use [`super::SwarmBehavior::VehicleCrew`] to seek vehicles, pulse
    /// `+activate`, and operate driver, top-MG gunner, and passenger seats once seated.
    pub enabled: bool,
    /// Fallback Z-up Quake coordinates (e.g., motor pool or vehicle spawn points) that unseated
    /// bots steer toward when no intact `ET_VEHICLE` entity has been observed in snapshots yet.
    pub vehicle_targets: Vec<[i32; 3]>,
    /// Interval in ticks between single-tick [`crate::protocol::buttons::BUTTON_ACTIVATE`] boarding
    /// pulses while unseated (`>= 1`, defaults to [`DEFAULT_ACTIVATE_PULSE_TICKS`]).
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

/// Configuration for a headless [`super::LoadTestSwarm`] session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SwarmConfig {
    /// Number of headless clients to spawn (`1..=128`).
    pub client_count: usize,
    /// Target server UDP address.
    pub server_addr: SocketAddr,
    /// Fixed input tick interval in milliseconds (`>= 1`).
    pub tick_ms: i32,
    /// When `true`, bots use [`crate::protocol::ProtocolProfile::EtGoldNative`] and advertise
    /// [`crate::systeminfo::EtGoldCapabilities::NATIVE_PROTOCOL`]; otherwise classic
    /// [`crate::protocol::ProtocolProfile::EtLegacy`].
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
