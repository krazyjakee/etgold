//! Community `.pk3` mirror fallback and the mirror index format written by
//! `etgold-mirror-pack`.
//!
//! A mirror is a flat static HTTP(S) directory:
//!
//! ```text
//! <base>/index.tsv.gz                         (or index.tsv)
//! <base>/<sha256_hex64>.pk3[.gz|.zst|.zip]    immutable, content-addressed
//! ```
//!
//! The index starts with [`MIRROR_INDEX_HEADER`] followed by deterministically sorted,
//! tab-separated records:
//!
//! ```text
//! <pak_checksum_hex8>\t<sha256_hex64>\t<size_bytes>\t<canonical_name>
//! <pak_checksum_hex8>\t<sha256_hex64>\t<size_bytes>\t<canonical_name>\t<encoding>\t<transfer_size>
//! ```
//!
//! The optional `encoding` / `transfer_size` columns describe compressed objects (see
//! [`crate::codec`]); records without them are `identity` objects exactly as in v1 indexes, and
//! the SHA-256 and size always describe the decompressed `.pk3`.
//!
//! `canonical_name` is `<mod>/<file>.pk3`. Game servers only publish the 32-bit unkeyed
//! `Com_BlockChecksum` of each pak (`sv_referencedPaks`) next to its name
//! (`sv_referencedPakNames`), so lookups key on the checksum and use the name to pick between
//! colliding entries (see [`MirrorIndex::lookup`]). Readers ignore additional trailing columns
//! so later index revisions can append fields without breaking v1 clients.

mod fingerprint;
mod http;
mod index;

pub use fingerprint::{Pk3Fingerprint, file_sha256_hex, inspect_pk3, sha256_bytes, sha256_hex};
pub use http::{FetchedMirrorIndex, MirrorIndexSource};
pub use index::{
    DEFAULT_MIRROR_URLS, MAX_MIRROR_INDEX_BYTES, MIRROR_INDEX_GZ, MIRROR_INDEX_HEADER,
    MIRROR_INDEX_TSV, MirrorEntry, MirrorIndex, STOCK_PAK_FILES, is_sha256_hex, is_stock_pak,
    mirror_cache_dir, parse_mirror_urls,
};
