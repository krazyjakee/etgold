//! Parser for Wolfenstein: Enemy Territory binary `.tag` files.
//!
//! Supports both `b"TAG1"` and stock W:ET `b"TAG3"` (`TAG_IDENT`) version `1` tag archives.

use etgold_vfs::Vfs;

use crate::error::ModelError;
use crate::types::{
    BinReader, MAX_QPATH, TagTransform, checked_offset, checked_span, non_negative_count,
};

/// Tag file magic identifier accepted by W:ET tooling (`TAG1`).
pub const TAG_MAGIC: &[u8; 4] = b"TAG1";

/// Stock Wolfenstein: Enemy Territory `.tag` magic identifier (`TAG_IDENT = "TAG3"`).
pub const TAG_MAGIC_WET: &[u8; 4] = b"TAG3";

/// Supported `.tag` format version (`TAG_VERSION`).
pub const TAG_VERSION: i32 = 1;

const TAG_HEADER_SIZE: usize = 16;
const TAG_ENTRY_SIZE: usize = MAX_QPATH + 12 + 36; // 112 bytes

/// Parsed binary `.tag` file containing named static attachment transforms.
#[derive(Debug, Clone, PartialEq)]
pub struct TagFile {
    /// Four-byte file magic (`b"TAG1"` or `b"TAG3"`).
    pub magic: [u8; 4],
    /// Format version (`1`).
    pub version: i32,
    /// Attachment transforms contained in this file.
    pub tags: Vec<TagTransform>,
}

impl TagFile {
    /// Parse a binary `.tag` file from raw bytes with strict bounds validation.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, ModelError> {
        let mut reader = BinReader::new(bytes);

        let magic = reader.read_array::<4>("tag.ident")?;
        if &magic != TAG_MAGIC && &magic != TAG_MAGIC_WET {
            return Err(ModelError::InvalidMagic {
                format: "TAG",
                expected: "TAG1 or TAG3",
                found: magic,
            });
        }

        let version = reader.read_i32("tag.version")?;
        if version != TAG_VERSION {
            return Err(ModelError::UnsupportedVersion {
                format: "TAG",
                expected: TAG_VERSION,
                found: version,
            });
        }

        let num_tags = non_negative_count(reader.read_i32("tag.num_tags")?, "tag.num_tags")?;
        let ofs_end = checked_offset(
            0,
            reader.read_i32("tag.ofs_end")?,
            bytes.len(),
            "tag.ofs_end",
        )?;

        checked_span(
            TAG_HEADER_SIZE,
            num_tags,
            TAG_ENTRY_SIZE,
            ofs_end,
            "tag.entries",
        )?;

        let mut tags = Vec::with_capacity(num_tags);
        for _ in 0..num_tags {
            let name = reader.read_cstr(MAX_QPATH, "tag.entry.name")?;
            let origin = reader.read_vec3("tag.entry.origin")?;
            let axis = reader.read_axis("tag.entry.axis")?;
            tags.push(TagTransform { name, origin, axis });
        }

        Ok(Self {
            magic,
            version,
            tags,
        })
    }

    /// Load and parse a `.tag` file from the virtual filesystem.
    pub fn load_from_vfs(vfs: &Vfs, path: &str) -> Result<Self, ModelError> {
        let bytes = vfs.read_bytes(path)?;
        Self::from_bytes(&bytes)
    }

    /// Find a tag by name (case-insensitive).
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&TagTransform> {
        self.tags
            .iter()
            .find(|tag| tag.name.eq_ignore_ascii_case(name))
    }

    /// Number of tags in this file.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tags.len()
    }

    /// Returns `true` if this file contains no tags.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tags.is_empty()
    }
}
