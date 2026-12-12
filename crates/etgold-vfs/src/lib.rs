//! Layered `.pk3` virtual filesystem, `sv_pure` MD4/CRC32 manifest, and HTTP/UDP autodownload.
//!
//! This crate is 100% pure Rust (Bevy-free) and implements Wolfenstein: Enemy Territory's
//! layered search path precedence, id Tech 3 `Com_BlockChecksum` / `Com_BlockChecksumKey`
//! pure-server verification, hardened `.pk3` autodownload, and the community mirror index /
//! verified mirror fallback shared with `etgold-mirror-pack`, including compressed and
//! ZIP-wrapped mirror objects.

pub mod binary_arch;
pub mod checksum;
pub mod codec;
pub mod download;
pub mod error;
pub mod etlegacy;
pub mod mirror;
pub mod path;
pub mod pure;
pub mod text;
pub mod vfs;
mod zip_guard;

pub use binary_arch::{BinaryArch, inspect_binary_arch, inspect_file_arch};
pub use checksum::{
    com_block_checksum, com_block_checksum_key, compute_pak_checksums_from_bytes, crc32_bytes,
    encode_crc32_table,
};
pub use codec::{
    MAX_DECOMPRESSION_RATIO, MAX_WRAPPER_ENTRIES, MAX_WRAPPER_OVERHEAD_BYTES,
    MIRROR_ACCEPT_ENCODING, MirrorEncoding, RATIO_GRACE_BYTES, UnwrappedPk3, encode_object,
    parse_object_name, unwrap_pk3_archive,
};
pub use download::{
    DEFAULT_MAX_DOWNLOAD_BYTES, DownloadProgress, HttpDownloadConfig, HttpDownloader,
    Pk3DownloadSink, Pk3DownloadTarget, UdpBlockStatus, UdpDownloadSession, hex_lower,
    is_public_ip, validate_http_url,
};
pub use error::VfsError;
pub use etlegacy::{
    ETLEGACY_OFFICIAL_BASE_URL, OfficialModArchive, parse_official_etlegacy_pk3,
    parse_release_list_url, parse_release_mod_archive,
};
pub use mirror::{
    DEFAULT_MIRROR_URLS, FetchedMirrorIndex, MAX_MIRROR_INDEX_BYTES, MIRROR_INDEX_GZ,
    MIRROR_INDEX_HEADER, MIRROR_INDEX_TSV, MirrorEntry, MirrorIndex, MirrorIndexSource,
    Pk3Fingerprint, STOCK_PAK_FILES, file_sha256_hex, inspect_pk3, is_sha256_hex, is_stock_pak,
    mirror_cache_dir, parse_mirror_urls, sha256_bytes, sha256_hex,
};
pub use path::{
    DLCACHE_DIR, is_valid_download_segment, normalize_vfs_dir, normalize_vfs_path,
    sanitize_download_path, sanitize_local_download_path, sanitize_map_stem,
};
pub use pure::{MAX_CP_COMMAND_LEN, PakInfo, PureState};
pub use text::{
    decode_et_text, decode_et_text_owned, decode_et_wire_text, decode_et_wire_text_owned,
    windows_1252_char,
};
pub use vfs::{
    LayerPriority, MAX_PK3_ENTRIES, MAX_PK3_ENTRY_BYTES, Vfs, VfsConfig, disk_pak_fingerprint,
    pk3_file_checksum, read_pk3_archive_entry,
};
