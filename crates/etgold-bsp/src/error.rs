//! Error types for Wolfenstein: Enemy Territory IBSP v47 parsing and patch tessellation.

use crate::types::LumpKind;

/// Errors returned while loading, parsing, validating, or tessellating a W:ET IBSP v47 map.
#[derive(Debug, thiserror::Error)]
pub enum BspError {
    /// Input buffer is shorter than the required 144-byte IBSP header.
    #[error("BSP data too short for header: expected at least {expected} bytes, got {actual}")]
    TruncatedHeader {
        /// Minimum required header size in bytes.
        expected: usize,
        /// Actual byte length of the input slice.
        actual: usize,
    },

    /// Header magic bytes do not equal `b"IBSP"`.
    #[error("invalid BSP magic bytes: expected \"IBSP\", got {found:?}")]
    InvalidMagic {
        /// The 4 magic bytes found at the start of the file.
        found: [u8; 4],
    },

    /// Header version is not Wolfenstein: Enemy Territory IBSP v47.
    #[error("unsupported BSP version: expected {expected}, got {found}")]
    UnsupportedVersion {
        /// Version number found in the header.
        found: i32,
        /// Expected version number (`47`).
        expected: i32,
    },

    /// A lump directory entry has a negative offset/length or exceeds the file bounds.
    #[error(
        "invalid bounds for lump {lump:?}: offset={offset}, length={length}, file_len={file_len}"
    )]
    InvalidLumpBounds {
        /// Lump identifier.
        lump: LumpKind,
        /// Raw signed offset from the lump directory.
        offset: i32,
        /// Raw signed byte length from the lump directory.
        length: i32,
        /// Total byte length of the BSP buffer.
        file_len: usize,
    },

    /// A fixed-stride lump's byte length is not divisible by its element struct size.
    #[error("lump {lump:?} length {length} is not divisible by element stride {stride}")]
    InvalidLumpStride {
        /// Lump identifier.
        lump: LumpKind,
        /// Byte length of the lump.
        length: usize,
        /// Required element byte stride.
        stride: usize,
    },

    /// A face entry contains an unknown `surfaceType` discriminant.
    #[error("invalid face type {raw} at face index {face_index}")]
    InvalidFaceType {
        /// Zero-based index of the face in the `Faces` lump.
        face_index: usize,
        /// Raw `i32` surface type value read from the lump.
        raw: i32,
    },

    /// The `VisData` lump header or payload size is malformed or truncated.
    #[error("invalid VisData lump: {reason}")]
    InvalidVisData {
        /// Description of the validation failure.
        reason: String,
    },

    /// The `Entities` lump contains malformed key-value syntax.
    #[error("entity lump parse error at byte offset {offset}: {reason}")]
    EntityParse {
        /// Approximate byte offset in the entity lump text.
        offset: usize,
        /// Description of the syntax error.
        reason: String,
    },

    /// Invalid input passed to Bezier patch tessellation.
    #[error("invalid Bezier patch: {reason}")]
    InvalidPatch {
        /// Description of why the patch cannot be tessellated.
        reason: String,
    },

    /// Lump contents are individually well-formed but structurally hostile (cyclic or shared BSP
    /// node tree, or index ranges that overlap enough to multiply loader allocations).
    #[error("invalid BSP structure: {reason}")]
    InvalidStructure {
        /// Description of the validation failure.
        reason: String,
    },

    /// Underlying virtual filesystem error when loading a map via [`etgold_vfs::Vfs`].
    #[error("VFS error loading BSP: {0}")]
    Vfs(#[from] etgold_vfs::VfsError),
}
