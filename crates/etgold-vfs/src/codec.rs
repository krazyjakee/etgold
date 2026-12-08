//! Compressed and wrapped community mirror objects.
//!
//! A mirror stores each pak either as `<sha256>.pk3` (identity) or as a compressed object
//! `<sha256>.pk3.gz`, `<sha256>.pk3.zst` or `<sha256>.pk3.zip` (a ZIP wrapper holding the
//! `.pk3`). The SHA-256 always names the **decompressed** `.pk3`.
//!
//! The client never trusts the declared encoding alone: magic bytes decide how a body is
//! decoded, so an object a web server already decoded via `Content-Encoding` is never decoded
//! twice, and a compressed object listed as `identity` is still unpacked. Every layer is
//! streamed with hard caps on the received bytes, the decoded size and the compression ratio,
//! and only the final `.pk3` bytes are verified (SHA-256 and `Com_BlockChecksum`) before
//! anything is installed.
//!
//! Supported: gzip (`flate2`), zstd (`ruzstd`, pure Rust) and single-`.pk3` ZIP wrappers.
//! `xz` is recognised but cannot be decoded (no xz decoder in the dependency graph), and HTTP
//! `Content-Encoding: br` is refused for the same reason (no brotli decoder). Both fail with
//! [`crate::VfsError::UnsupportedEncoding`], so the client falls through to the next mirror or
//! the server's UDP download.

mod mirror_codec;
mod unwrap;

#[cfg(test)]
mod tests;

pub use mirror_codec::{
    MirrorEncoding, encode_object, parse_object_name, probe_pk3_compressibility,
};
pub use unwrap::{UnwrappedPk3, unwrap_pk3_archive};
pub(crate) use unwrap::{check_ratio, decode_mirror_object, http_content_coding};

/// Largest accepted ratio of decoded bytes to received (compressed) bytes, enforced once
/// [`RATIO_GRACE_BYTES`] have been decoded.
pub const MAX_DECOMPRESSION_RATIO: u64 = 100;

/// Decoded bytes allowed before [`MAX_DECOMPRESSION_RATIO`] applies (tiny objects compress
/// extremely well).
pub const RATIO_GRACE_BYTES: u64 = 1024 * 1024;

/// Most entries a single-`.pk3` ZIP wrapper may hold (the pak plus readme, screenshots, ...).
pub const MAX_WRAPPER_ENTRIES: usize = 64;

/// Extra bytes a ZIP wrapper may add around its `.pk3` (headers, readme, screenshots).
pub const MAX_WRAPPER_OVERHEAD_BYTES: u64 = 16 * 1024 * 1024;

/// `Accept-Encoding` sent for identity mirror objects: only codings the client can decode.
/// Objects that are already compressed are requested with `identity`.
pub const MIRROR_ACCEPT_ENCODING: &str = "gzip, zstd";
