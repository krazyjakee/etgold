//! Error types for the ETGold dedicated server (`etgold-server`).

use thiserror::Error;

/// Errors returned by [`crate::DedicatedServer`] and its subsystems.
#[derive(Debug, Error)]
pub enum ServerError {
    /// Network / Protocol 84 framing or socket error.
    #[error("network error: {0}")]
    Net(#[from] etgold_net::NetError),
    /// Virtual filesystem error.
    #[error("vfs error: {0}")]
    Vfs(#[from] etgold_vfs::VfsError),
    /// BSP map parsing error.
    #[error("bsp error: {0}")]
    Bsp(#[from] etgold_bsp::BspError),
    /// Cvar or InfoString error.
    #[error("cvar error: {0}")]
    Cvar(#[from] etgold_cvar::CvarError),
    /// OS / filesystem I/O error.
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    /// Server configuration error.
    #[error("invalid server configuration: {0}")]
    Config(String),
    /// Requested map could not be located in the VFS.
    #[error("map not found: {0}")]
    MapNotFound(String),
    /// Dynamic game module (`qagame`) load or ABI error.
    #[error("game ABI error: {0}")]
    GameAbi(String),
}
