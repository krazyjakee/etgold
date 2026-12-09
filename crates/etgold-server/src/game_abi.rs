//! Game module ABI host: native `qagame.mp.*` `dllEntry` / `vmMain` FFI host with ET:Legacy
//! `vm_ext.h` extensions, plus a pure-Rust [`BuiltinClassicGameHost`] fallback for tests and
//! mod-free Classic servers.

pub mod bridge_host;
mod builtin_classic;
mod ffi_types;
mod native_host;
mod pc_lexer;
#[cfg(test)]
mod tests;
mod traits;

pub use bridge_host::{
    BinaryArch, BridgeGameHost, QagameBridgeTransport, inspect_binary_arch, inspect_file_arch,
};
pub use builtin_classic::BuiltinClassicGameHost;
pub(crate) use builtin_classic::sanitized_player_name;
pub use ffi_types::{
    CEntityShared, CEntityState, COrientation, CPlane, CPlayerState, CQTime, CSharedEntity, CTrace,
    CTrajectory, CUserCmd, CVmCvar, ET_LEGACY_SERVER_VERSION_INT, GameExport, HostCombatEvent,
    SVF_BROADCAST, SVF_CLIENTMASK, SVF_NOCLIENT, SVF_NOTSINGLECLIENT, SVF_SINGLECLIENT,
    SnapshotEntityEntry, etl_version, game_import,
};
pub use native_host::{LocatedGameData, NativeGameHost, SyscallFn, etgold_qagame_syscall};
pub(crate) use native_host::{cluster_areas_visible_in_pvs, collect_box_cluster_areas};
pub use pc_lexer::{CPcToken, pc_token};
pub use traits::{GameEngineBridge, GameHost, qagame_library_candidates, qagame_library_name};
