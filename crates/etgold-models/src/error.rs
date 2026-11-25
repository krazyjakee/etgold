//! Error types for `etgold-models`.

/// Errors returned when loading, parsing, or evaluating W:ET model and animation assets.
#[derive(Debug, thiserror::Error)]
pub enum ModelError {
    /// Binary file header magic did not match the expected 4-byte identifier.
    #[error("invalid {format} magic: expected {expected}, found {found:02x?}")]
    InvalidMagic {
        /// Format name (e.g. `"MD3"`, `"MDM"`, `"MDX"`, `"MDS"`, `"TAG"`).
        format: &'static str,
        /// Expected magic string.
        expected: &'static str,
        /// Actual 4 bytes found.
        found: [u8; 4],
    },

    /// Binary format version is not supported.
    #[error("unsupported {format} version: expected {expected}, found {found}")]
    UnsupportedVersion {
        /// Format name.
        format: &'static str,
        /// Expected version number.
        expected: i32,
        /// Actual version number found.
        found: i32,
    },

    /// Input buffer ended before the required bytes could be read.
    #[error(
        "unexpected EOF while reading {context}: needed {required} bytes, only {available} available"
    )]
    UnexpectedEof {
        /// Description of the structure being read.
        context: &'static str,
        /// Number of bytes required.
        required: usize,
        /// Number of bytes actually available.
        available: usize,
    },

    /// A file offset was negative, out of bounds, or caused integer overflow.
    #[error("invalid offset in {context}: offset {offset} outside buffer of {size} bytes")]
    InvalidOffset {
        /// Description of the offset field.
        context: &'static str,
        /// Raw or computed offset value.
        offset: i64,
        /// Total buffer or section size.
        size: usize,
    },

    /// An element count was negative or unreasonably large / inconsistent.
    #[error("invalid count in {context}: {count}")]
    InvalidCount {
        /// Description of the count field.
        context: &'static str,
        /// Raw count value.
        count: i32,
    },

    /// A bone index was out of range or created a cycle in the bone hierarchy.
    #[error("invalid bone index in {context}: {index} (num_bones = {num_bones})")]
    InvalidBoneIndex {
        /// Context where the bone index appeared.
        context: &'static str,
        /// Offending bone index.
        index: i32,
        /// Total bone count in the skeleton.
        num_bones: usize,
    },

    /// The skeleton bone hierarchy contains a cycle.
    #[error("cyclic bone hierarchy detected at bone {bone_index}")]
    CyclicBoneHierarchy {
        /// Bone index involved in the cycle.
        bone_index: usize,
    },

    /// Requested animation frame index is out of bounds.
    #[error("frame index {frame} out of range (num_frames = {num_frames})")]
    InvalidFrameIndex {
        /// Requested frame index.
        frame: usize,
        /// Total frame count.
        num_frames: usize,
    },

    /// Requested surface index is out of bounds.
    #[error("surface index {surface} out of range (num_surfaces = {num_surfaces})")]
    InvalidSurfaceIndex {
        /// Requested surface index.
        surface: usize,
        /// Total surface count.
        num_surfaces: usize,
    },

    /// A triangle or collapse-map vertex index exceeded the surface vertex count.
    #[error("vertex index {index} out of range in surface '{surface}' (num_verts = {num_verts})")]
    InvalidVertexIndex {
        /// Name of the offending surface.
        surface: String,
        /// Offending vertex index.
        index: i32,
        /// Total vertices in the surface.
        num_verts: usize,
    },

    /// Requested tag was not found.
    #[error("tag not found: '{name}'")]
    TagNotFound {
        /// Tag name that was looked up.
        name: String,
    },

    /// A text configuration file (`.skin`, `character.cfg`, `animation.cfg`, `.aninc`) failed to parse.
    #[error("failed to parse {format} at line {line}: {message}")]
    ParseText {
        /// Format name.
        format: &'static str,
        /// 1-based line number.
        line: usize,
        /// Detailed error message.
        message: String,
    },

    /// Virtual filesystem error while loading an asset.
    #[error("VFS error: {0}")]
    Vfs(#[from] etgold_vfs::VfsError),
}
