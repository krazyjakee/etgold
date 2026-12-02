//! Bevy-free Protocol 84 & ETGold dedicated server crate (`etgold-server`).
//!
//! Provides:
//! - Classic Protocol 84 dedicated server compatible with ET 2.60b, ET:Legacy, and ETGold clients
//!   (#49), including `sv_pure` pak verification, `.pk3` downloads, RCON, master heartbeats,
//!   `CollisionWorld` integration, and native `qagame.mp.*` ABI hosting (`dllEntry`/`vmMain` +
//!   ET:Legacy `vm_ext.h`).
//! - Native-mode gating at map load, `[err_dialog]` legacy-client rejection with
//!   `sv_etgoldRequiredMessage` validation, Classic → Native `disconnect`, and mixed-rotation
//!   startup warnings (#50).

pub mod challenge;
pub mod client;
pub mod config;
pub mod error;
pub mod game_abi;
pub mod master;
pub mod pure;
pub mod server;
pub mod world;

pub use challenge::{CHALLENGE_MIN_INTERVAL, CHALLENGE_TTL, ChallengeTable, MAX_CHALLENGES};
pub use client::{ClientSlotState, ServerClient, detect_client_profile};
pub use config::{
    CLASSIC_MAX_CLIENTS, CLASSIC_MAX_GAMETYPE, CLASSIC_MAX_GENTITIES,
    DEFAULT_ETGOLD_REQUIRED_MESSAGE, DEFAULT_SV_FPS, DEFAULT_SV_TIMEOUT_SECS,
    DEFAULT_SV_ZOMBIETIME_SECS, MAX_ETGOLD_REQUIRED_MESSAGE_LEN, MapDescriptor,
    NATIVE_MAX_CLIENTS, NATIVE_MAX_GENTITIES, ServerConfig, check_mixed_map_rotation,
    validate_etgold_required_message,
};
pub use error::ServerError;
pub use game_abi::{
    BuiltinClassicGameHost, CPlane, CQTime, CTrace, GameEngineBridge, GameExport, GameHost,
    LocatedGameData, NativeGameHost, SyscallFn, game_import, qagame_library_name,
};
pub use master::{
    MASTER_HEARTBEAT_INTERVAL, MAX_MASTER_SERVERS, MasterManager, RCON_MIN_INTERVAL, RconGuard,
    RconVerdict,
};
pub use pure::{
    ClientDownload, MAX_DOWNLOAD_BLOCK_SIZE, MAX_DOWNLOAD_FILE_BYTES, PureManifest,
    PureVerifyResult,
};
pub use server::{DedicatedServer, MAX_DATAGRAMS_PER_FRAME};
pub use world::{ServerWorld, tokenize_entity_string};
