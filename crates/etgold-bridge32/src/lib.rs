//! Out-of-process worker bridge for legacy 32-bit x86 (`i386`) and third-party native modules
//! (`cgame`, `qagame`, `pbcl`, `pbsv`) (#241, #247).
//!
//! This crate is 100% Bevy-free. The `etgold-bridge32` binary can be cross-compiled for 32-bit
//! x86 (`i686-unknown-linux-gnu` / `i686-pc-windows-msvc`) to host closed-source 32-bit mod
//! libraries (`etpro`, `jaymod`, `silent`, `nitmod`, PunkBuster) out-of-process on 64-bit
//! ETGold hosts, communicating strictly over length-prefixed IPC frames.
//!
//! **Status: experimental scaffold.** The IPC protocol, trust policy, process isolation, reply
//! deadlines and module hash pinning work, but the engine trap table is not implemented: a
//! module's first `trap_*` syscall stops the worker (see [`loader`]). Real mod binaries call
//! traps from `CG_Init`, so they cannot run on the bridge yet. Isolation protects the host from
//! crashes and hangs; it does not restrict what a loaded module can read, write or send (see
//! [`sandbox`]).

pub mod loader;
pub mod process_transport;
pub mod sandbox;
pub mod worker;

pub use loader::{
    LoadedNativeCGame, MAX_MODULE_FILE_BYTES, UNIMPLEMENTED_TRAP_MESSAGE, read_module_file,
    sha256_file_hex, sha256_hex,
};
pub use process_transport::{
    DEFAULT_RESPONSE_TIMEOUT, ProcessBridgeConfig, ProcessBridgeTransport,
};
pub use sandbox::{SandboxConfig, SandboxReport, apply_worker_sandbox, os_hardening_supported};
pub use worker::{WorkerConfig, run_stdio_worker};
