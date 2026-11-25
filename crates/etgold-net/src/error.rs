//! Error types for Protocol 84 & ET:Legacy networking.

use std::io;

use etgold_cvar::CvarError;
use etgold_vfs::VfsError;
use thiserror::Error;

/// Errors returned by `etgold-net` transport, OOB, netchan, bitstream, and protocol operations.
#[derive(Debug, Error)]
pub enum NetError {
    /// Underlying UDP socket I/O error.
    #[error("network I/O error: {0}")]
    Io(#[from] io::Error),

    /// Invalid or malformed `InfoString` payload.
    #[error("invalid info string: {0}")]
    Cvar(#[from] CvarError),

    /// VFS or UDP autodownload session error.
    #[error("VFS/download error: {0}")]
    Vfs(#[from] VfsError),

    /// Bitstream or packet buffer overflowed its capacity while writing.
    #[error("message buffer overflow (capacity {max} bytes)")]
    BufferOverflow {
        /// Maximum buffer capacity in bytes.
        max: usize,
    },

    /// Attempted to read past the end of a bitstream or packet.
    #[error("unexpected end of message/packet: {0}")]
    UnexpectedEof(&'static str),

    /// Invalid bit width passed to bitstream reader/writer.
    #[error("invalid bit count {0} (must be in -31..=32)")]
    InvalidBitCount(i32),

    /// Corrupted or invalid Huffman bitstream.
    #[error("invalid Huffman stream: {0}")]
    Huffman(&'static str),

    /// Malformed out-of-band (OOB) packet.
    #[error("invalid OOB packet: {0}")]
    InvalidOob(String),

    /// Malformed or oversized Netchan packet/fragment.
    #[error("invalid Netchan packet: {0}")]
    InvalidNetchan(String),

    /// Invalid Protocol 84 server/client message or delta field.
    #[error("protocol error: {0}")]
    Protocol(String),

    /// Operation attempted in an incompatible [`crate::ConnectionState`].
    #[error("invalid client state: {0}")]
    InvalidState(&'static str),

    /// Reliable command ring buffer overflowed because too many commands are unacknowledged.
    #[error("reliable command queue overflow (max {0} unacknowledged commands)")]
    ReliableOverflow(usize),

    /// Server address string could not be parsed or resolved (`NET_StringToAdr`).
    #[error("bad server address: {0}")]
    BadAddress(String),

    /// Missing, truncated, or conflicting `etkey` file.
    #[error("invalid etkey: {0}")]
    InvalidEtkey(String),

    /// User-facing precondition for a console command (`rcon`, `reconnect`, `serverstatus`, ...).
    #[error("{0}")]
    Command(String),
}
