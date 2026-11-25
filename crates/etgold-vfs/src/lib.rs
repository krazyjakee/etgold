//! Layered `.pk3` virtual filesystem, `sv_pure` MD4/CRC32 manifest, and HTTP/UDP autodownload.
//!
//! This crate is 100% pure Rust (Bevy-free) and implements Wolfenstein: Enemy Territory's
//! layered search path precedence, id Tech 3 `Com_BlockChecksum` / `Com_BlockChecksumKey`
//! pure-server verification, and hardened `.pk3` autodownload.

pub mod checksum;
pub mod download;
pub mod error;
pub mod path;
pub mod pure;
pub mod vfs;

pub use checksum::{
    com_block_checksum, com_block_checksum_key, compute_pak_checksums_from_bytes, crc32_bytes,
    encode_crc32_table,
};
pub use download::{
    DEFAULT_MAX_DOWNLOAD_BYTES, DownloadProgress, HttpDownloadConfig, HttpDownloader,
    UdpBlockStatus, UdpDownloadSession,
};
pub use error::VfsError;
pub use path::{normalize_vfs_dir, normalize_vfs_path, sanitize_download_path};
pub use pure::{PakInfo, PureState};
pub use vfs::{Vfs, VfsConfig};
