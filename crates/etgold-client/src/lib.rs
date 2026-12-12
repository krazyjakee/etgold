//! ETGold Bevy 0.20 Wolfenstein: Enemy Territory client library target.
//!
//! Exposes client plugins, resources, messages, and systems for integration tests
//! (such as `tests/headless_app.rs`).

// Bevy system queries are inherently verbose; Bevy recommends allowing this lint.
#![allow(clippy::type_complexity)]

pub mod audio;
pub mod bridge;
pub mod cmd;
pub mod config;
pub mod crash;
pub mod demo_play;
pub mod diagnostics;
pub mod hardware_profile;
pub mod i18n;
pub mod input;
pub mod logging;
pub mod motd;
pub mod net_features;
pub mod profile;
pub mod render;
pub mod roq;
pub mod screenshot;
#[cfg(test)]
mod test_collision;
pub mod ui;
pub mod vfx;
