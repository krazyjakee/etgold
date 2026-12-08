//! Error types for `etgold-vfs`.

use std::path::PathBuf;
use std::string::FromUtf8Error;

/// Errors returned by virtual filesystem, pure manifest, and autodownload operations.
#[derive(Debug, thiserror::Error)]
pub enum VfsError {
    /// Requested file was not found in any active VFS layer.
    #[error("file not found in VFS: {0}")]
    NotFound(String),

    /// A VFS path failed normalization or security validation (e.g. `..`, leading `/`, null byte).
    #[error("invalid VFS path '{path}': {reason}")]
    InvalidPath {
        /// The rejected input path.
        path: String,
        /// Explanation of why the path was rejected.
        reason: &'static str,
    },

    /// A download path failed strict `<mod>/<filename>.pk3` sanitization.
    #[error("unsafe download path '{path}': {reason}")]
    UnsafeDownloadPath {
        /// The rejected download path.
        path: String,
        /// Explanation of why the path was rejected.
        reason: &'static str,
    },

    /// A download URL had an unsupported or malformed scheme.
    #[error("invalid download URL '{url}': {reason}")]
    InvalidUrl {
        /// The rejected URL.
        url: String,
        /// Explanation of why the URL was rejected.
        reason: &'static str,
    },

    /// A file read was blocked because `sv_pure 1` is active and the asset is not in a pure `.pk3`.
    #[error("blocked by sv_pure 1: '{0}' is not in an authorized pure pk3")]
    PureViolation(String),

    /// File contents were not valid UTF-8 when read via `read_string`.
    #[error("invalid UTF-8 in VFS file '{path}': {source}")]
    InvalidUtf8 {
        /// Normalized VFS path.
        path: String,
        /// Underlying UTF-8 error.
        #[source]
        source: FromUtf8Error,
    },

    /// Underlying filesystem I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Error reading or indexing a `.pk3` (ZIP) archive.
    #[error("PK3 archive error in '{path}': {source}")]
    Zip {
        /// Path to the `.pk3` archive.
        path: PathBuf,
        /// Underlying ZIP error.
        #[source]
        source: zip::result::ZipError,
    },

    /// HTTP transport or status error during autodownload.
    #[error("HTTP download error: {0}")]
    Http(#[source] Box<ureq::Error>),

    /// Download exceeded the configured maximum allowed byte size.
    #[error("download exceeded size limit ({received} > {limit} bytes)")]
    DownloadTooLarge {
        /// Bytes received (or declared via `Content-Length`).
        received: u64,
        /// Maximum allowed bytes.
        limit: u64,
    },

    /// Download was cancelled via the cancellation flag.
    #[error("download cancelled")]
    DownloadCancelled,

    /// An out-of-order block arrived during a UDP `svc_download` session.
    #[error("unexpected UDP download block: expected {expected}, got {got}")]
    UnexpectedDownloadBlock {
        /// Next sequential block number expected.
        expected: u32,
        /// Block number received from server.
        got: u32,
    },

    /// A `.pk3` entry declares or decompresses to more than the allowed size (ZIP bomb guard).
    #[error("PK3 entry '{path}' exceeds size limit ({size} > {limit} bytes)")]
    EntryTooLarge {
        /// Archive path and entry index.
        path: String,
        /// Declared or decompressed size that exceeded the limit.
        size: u64,
        /// Maximum allowed decompressed size.
        limit: u64,
    },

    /// A ZIP archive declares more central-directory entries than allowed (metadata OOM guard).
    #[error("archive '{path}' declares {count} entries (limit {limit})")]
    TooManyZipEntries {
        /// Archive path.
        path: PathBuf,
        /// Declared entry count.
        count: u64,
        /// Maximum allowed entry count.
        limit: u64,
    },

    /// A download's size differs from the size announced by the server or `Content-Length`.
    #[error("download size mismatch: got {received} bytes, expected {expected}")]
    IncompleteDownload {
        /// Bytes actually received.
        received: u64,
        /// Bytes announced by the server (`Content-Length` / `svc_download` size).
        expected: u64,
    },

    /// A downloaded `.pk3` does not match the checksum the server referenced.
    #[error("downloaded '{path}' has checksum {actual}, but the server expects {expected}")]
    ChecksumMismatch {
        /// Download path (`<mod>/<file>.pk3`).
        path: String,
        /// Checksum from `sv_referencedPaks`.
        expected: i32,
        /// Checksum of the received archive.
        actual: i32,
    },

    /// Protocol state error during a download session.
    #[error("download protocol error: {0}")]
    DownloadProtocol(String),

    /// A mirrored `.pk3` does not match the SHA-256 digest listed in the mirror index.
    #[error("downloaded '{path}' has SHA-256 {actual}, but the mirror index lists {expected}")]
    Sha256Mismatch {
        /// Download path (`<mod>/<file>.pk3`).
        path: String,
        /// Lowercase hex digest from the mirror index.
        expected: String,
        /// Lowercase hex digest of the received file.
        actual: String,
    },

    /// A mirror `index.tsv` / `index.tsv.gz` is malformed.
    #[error("invalid mirror index: {0}")]
    MirrorIndex(String),

    /// A mirror object or HTTP response uses an encoding this build cannot decode (`xz`, `br`,
    /// an encoding from a later index revision, ...).
    #[error("unsupported encoding: {0}")]
    UnsupportedEncoding(String),

    /// A compressed or ZIP-wrapped mirror object was rejected: corrupt compressed data, a
    /// decompression ratio above the limit, nested compression, or a wrapper with path
    /// traversal, symlink, encrypted, nested-archive or several `.pk3` entries.
    #[error("rejected compressed mirror object: {0}")]
    CompressedObject(String),

    /// A `.pk3` is structurally broken (truncated entries, sizes that do not match the
    /// central directory, ...).
    #[error("corrupt PK3 archive '{path}': {reason}")]
    CorruptArchive {
        /// Path to the `.pk3` archive.
        path: PathBuf,
        /// What is wrong with it.
        reason: String,
    },
}

impl From<ureq::Error> for VfsError {
    fn from(err: ureq::Error) -> Self {
        Self::Http(Box::new(err))
    }
}
