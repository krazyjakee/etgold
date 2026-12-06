//! CLI argument parsing, scene automation, and capture/watch pipeline for `etgold-client`.
//!
//! Extracted as a top-level sibling crate above `etgold-client-lib` so CLI/capture edits and
//! CLI unit tests compile and link independently of the core client library.

#![allow(clippy::type_complexity)]

// Re-import only the `etgold-client-lib` modules referenced by capture/cli under
// `crate::<module>` paths so moved modules keep identical internal paths.
use etgold_client_lib::{
    bridge, cmd, config, diagnostics, hardware_profile, input, render, screenshot, ui, vfx,
};

pub mod capture;
pub mod cli;

pub use cli::*;
