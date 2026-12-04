//! Headless multi-client load-test swarm (up to 128 [`crate::NetClient`] instances).
//!
//! This module is gated behind `#[cfg(any(test, feature = "load-test-swarm"))]` and is disabled by
//! default so production/release builds never carry load-testing machinery.

mod behavior;
mod config;
mod runner;
#[cfg(test)]
mod tests;

pub use behavior::{
    SwarmBehavior, SwarmVehicleContext, SwarmVehicleRole, generate_scripted_usercmd,
    generate_vehicle_usercmd,
};
pub use config::{
    DEFAULT_ACTIVATE_PULSE_TICKS, DEFAULT_SWARM_TICK_MS, MAX_SWARM_CLIENTS, SwarmConfig,
    SwarmVehicleConfig, VEHICLE_TYPE_TANK, VEHICLE_TYPE_TRANSPORT_TRUCK,
};
pub use runner::{LoadTestSwarm, SwarmClient, SwarmStats};
