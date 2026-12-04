//! `etgold-mirror-pack`: turns directories of `.pk3` archives into the flat, content-addressed
//! community mirror layout consumed by ETGold's mirror fallback (`cl_mirrorURLs`):
//!
//! ```text
//! <output>/index.tsv
//! <output>/index.tsv.gz
//! <output>/<sha256_hex64>.pk3[.gz|.zst]
//! ```
//!
//! Checksums, the index format, the object encoders and the parser all come from `etgold-vfs`,
//! so a packed mirror is read by the client exactly as it was written. See
//! `docs/mirror-hosting.md`.

mod config;
mod index;
mod packer;

pub use config::{
    AUTO_MIN_SAVING_PERCENT, CompressMode, DenyList, LinkMode, PackError, PackOptions, PackReport,
    SkipReason,
};
pub use packer::pack;
