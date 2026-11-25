//! Error types for cvar operations, `InfoString` validation, and `vstr` expansion.

use thiserror::Error;

/// Errors returned by cvar registry, `InfoString`, and config expansion operations.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CvarError {
    /// Cvar name is empty or contains forbidden characters (`\`, `"`, `;`, or whitespace).
    #[error("invalid cvar name '{0}': cannot be empty or contain whitespace, '\\', '\"', or ';'")]
    InvalidName(String),

    /// Attempted to modify a `CvarFlags::ROM` cvar without forcing.
    #[error("cvar '{0}' is read-only (ROM)")]
    ReadOnly(String),

    /// Attempted to modify a `CvarFlags::INIT` cvar after initialization without forcing.
    #[error("cvar '{0}' is write-protected (INIT) and can only be set at startup")]
    WriteProtected(String),

    /// Attempted to modify a `CvarFlags::CHEAT` cvar while cheats are disabled.
    #[error("cvar '{0}' is cheat-protected (cheats are disabled)")]
    CheatProtected(String),

    /// A server or VM tried to modify a `CvarFlags::PROTECTED` cvar.
    #[error("cvar '{0}' is protected and cannot be set by a server")]
    Protected(String),

    /// A server tried to modify a cvar that is not server-settable (`CL_SystemInfoChanged`).
    #[error("server is not allowed to set cvar '{0}'")]
    ServerNotAllowed(String),

    /// `unset` on a cvar that was registered by the engine rather than created by the user.
    #[error("cvar '{0}' is not user created")]
    NotUserCreated(String),

    /// Named cvar does not exist in the registry.
    #[error("cvar '{0}' not found")]
    NotFound(String),

    /// `InfoString` key is empty or contains forbidden characters (`\`, `"`, `;`).
    #[error("invalid InfoString key '{0}': cannot be empty or contain '\\', '\"', or ';'")]
    InvalidInfoKey(String),

    /// `InfoString` value contains forbidden characters (`\`, `"`, `;`).
    #[error("invalid InfoString value for key '{key}': cannot contain '\\', '\"', or ';'")]
    InvalidInfoValue {
        /// Key whose value was rejected.
        key: String,
        /// Rejected value.
        value: String,
    },

    /// Serialized `InfoString` would exceed [`crate::MAX_INFO_STRING`] bytes.
    #[error("InfoString exceeds maximum length of {max} bytes (got {actual})")]
    InfoStringTooLong {
        /// Resulting byte length.
        actual: usize,
        /// Maximum permitted byte length.
        max: usize,
    },

    /// `vstr` expansion exceeded maximum recursion depth or encountered a cycle.
    #[error("vstr expansion limit ({max_depth}) or cycle detected at cvar '{name}'")]
    VstrRecursionLimit {
        /// Cvar name where the cycle or depth limit was encountered.
        name: String,
        /// Maximum allowed expansion depth.
        max_depth: usize,
    },
}
