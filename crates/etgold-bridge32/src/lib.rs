//! Sandboxed out-of-process worker bridge for legacy 32-bit x86 (`i386`) and third-party
//! native modules (`cgame`, `qagame`, `pbcl`, `pbsv`) (#241, #247).
//!
//! This crate is 100% Bevy-free. The `etgold-bridge32` binary can be cross-compiled for 32-bit
//! x86 (`i686-unknown-linux-gnu` / `i686-pc-windows-msvc`) to host closed-source 32-bit mod
//! libraries (`etpro`, `jaymod`, `silent`, `nitmod`, PunkBuster) out-of-process on 64-bit
//! ETGold hosts, communicating strictly over length-prefixed IPC frames.

pub mod loader;
pub mod process_transport;
pub mod sandbox;
pub mod worker;

pub use loader::{LoadedNativeCGame, MAX_MODULE_FILE_BYTES, sha256_file_hex};
pub use process_transport::{ProcessBridgeConfig, ProcessBridgeTransport};
pub use sandbox::{SandboxConfig, SandboxReport, apply_worker_sandbox};
pub use worker::{WorkerConfig, run_stdio_worker};
