use std::collections::HashSet;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use etgold_vfs::{
    DEFAULT_MAX_DOWNLOAD_BYTES, MirrorEncoding, MirrorEntry, MirrorIndex, is_sha256_hex,
};

/// `--compress auto` keeps a compressed object only when it is at least this many percent
/// smaller than the raw `.pk3`.
pub const AUTO_MIN_SAVING_PERCENT: u64 = 5;

const XZ_UNSUPPORTED: &str = "xz is not supported by this build (no xz encoder or decoder \
                              in the dependency graph); use gzip, zstd or auto";

/// How new objects are compressed (`--compress`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CompressMode {
    /// Plain `<sha256>.pk3` objects (readable by every client, including older builds).
    #[default]
    None,
    /// Always `<sha256>.pk3.gz`.
    Gzip,
    /// Always `<sha256>.pk3.zst`.
    Zstd,
    /// The smallest of gzip and zstd when it saves at least [`AUTO_MIN_SAVING_PERCENT`],
    /// otherwise plain `.pk3`.
    Auto,
}

impl CompressMode {
    /// Encodings an existing object may have to be reused under this mode.
    pub(crate) fn allows(self, encoding: &MirrorEncoding) -> bool {
        match self {
            Self::None => *encoding == MirrorEncoding::Identity,
            Self::Gzip => *encoding == MirrorEncoding::Gzip,
            Self::Zstd => *encoding == MirrorEncoding::Zstd,
            Self::Auto => matches!(
                encoding,
                MirrorEncoding::Identity | MirrorEncoding::Gzip | MirrorEncoding::Zstd
            ),
        }
    }
}

impl FromStr for CompressMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "none" => Ok(Self::None),
            "gzip" => Ok(Self::Gzip),
            "zstd" => Ok(Self::Zstd),
            "auto" => Ok(Self::Auto),
            "xz" => Err(XZ_UNSUPPORTED.to_owned()),
            other => Err(format!(
                "unknown compression '{other}' (expected none, gzip, zstd or auto)"
            )),
        }
    }
}

/// How `<sha256>.pk3` objects are placed in the output directory.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum LinkMode {
    /// Copy the bytes (portable; works with every sync tool).
    #[default]
    Copy,
    /// Hard-link to the source (same filesystem only, no extra disk space).
    Hardlink,
    /// Symlink to the absolute source path (sync tools must follow links).
    Symlink,
}

impl FromStr for LinkMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_ascii_lowercase().as_str() {
            "copy" => Ok(Self::Copy),
            "hardlink" => Ok(Self::Hardlink),
            "symlink" => Ok(Self::Symlink),
            other => Err(format!(
                "unknown mode '{other}' (expected copy, hardlink or symlink)"
            )),
        }
    }
}

/// Names (`<mod>/<file>.pk3` or `<file>.pk3`, case-insensitive) and SHA-256 digests that must
/// never be mirrored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DenyList {
    names: HashSet<String>,
    sha256: HashSet<String>,
}

impl DenyList {
    /// Parses a deny-list: one name or SHA-256 per line; `#` starts a comment.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let mut list = Self::default();
        for line in text.lines() {
            let item = line.split('#').next().unwrap_or_default().trim();
            if item.is_empty() {
                continue;
            }
            if is_sha256_hex(item) {
                list.sha256.insert(item.to_ascii_lowercase());
            } else {
                list.names
                    .insert(with_pk3_suffix(&item.to_ascii_lowercase()));
            }
        }
        list
    }

    /// Reads and parses a deny-list file.
    pub fn load(path: &Path) -> io::Result<Self> {
        Ok(Self::parse(&fs::read_to_string(path)?))
    }

    /// Adds every rule of `other`.
    pub fn extend(&mut self, other: Self) {
        self.names.extend(other.names);
        self.sha256.extend(other.sha256);
    }

    /// Whether the list has no rules.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && self.sha256.is_empty()
    }

    pub(crate) fn denies_name(&self, canonical_name: &str) -> bool {
        let lower = canonical_name.to_ascii_lowercase();
        let file = lower.rsplit('/').next().unwrap_or(&lower);
        self.names.contains(&lower) || self.names.contains(file)
    }

    pub(crate) fn denies_sha256(&self, sha256: &str) -> bool {
        self.sha256.contains(&sha256.to_ascii_lowercase())
    }
}

fn with_pk3_suffix(name: &str) -> String {
    if name.ends_with(".pk3") {
        name.to_owned()
    } else {
        format!("{name}.pk3")
    }
}

/// What to pack and where.
#[derive(Debug, Clone)]
pub struct PackOptions {
    /// Input directories (scanned recursively) or single `.pk3` files.
    pub inputs: Vec<PathBuf>,
    /// Flat output directory.
    pub output: PathBuf,
    /// How objects are placed.
    pub mode: LinkMode,
    /// Mod folder for `.pk3` files lying directly in an input directory (default `etmain`).
    pub flat_mod: String,
    /// Additional exclusions (stock paks are always excluded).
    pub deny: DenyList,
    /// Delete `<sha256>.pk3` objects in the output that are no longer indexed.
    pub prune: bool,
    /// Largest `.pk3` to mirror (clients refuse bigger downloads).
    pub max_bytes: u64,
    /// Compression of new objects. The library defaults to [`CompressMode::None`]; the
    /// `etgold-mirror-pack` command defaults to [`CompressMode::Auto`].
    pub compress: CompressMode,
    /// Also accept `.gz` / `.zst` / `.zip` inputs (and `.pk3.gz`, ...) holding a single
    /// `.pk3`, and index the unwrapped pak.
    pub import_wrapped: bool,
}

impl PackOptions {
    /// Options with defaults for everything but the inputs and the output.
    #[must_use]
    pub fn new(inputs: Vec<PathBuf>, output: PathBuf) -> Self {
        Self {
            inputs,
            output,
            mode: LinkMode::Copy,
            flat_mod: "etmain".to_owned(),
            deny: DenyList::default(),
            prune: false,
            max_bytes: DEFAULT_MAX_DOWNLOAD_BYTES,
            compress: CompressMode::None,
            import_wrapped: false,
        }
    }
}

/// Why an input `.pk3` was not mirrored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkipReason {
    /// Stock W:ET archive (`pak0`..`pak2`, `mp_bin`).
    Stock,
    /// Matched the deny-list.
    Denied,
    /// The `<mod>/<file>.pk3` name cannot be downloaded by clients.
    InvalidName(String),
    /// Larger than [`PackOptions::max_bytes`].
    TooLarge(u64),
    /// Not a well-formed `.pk3` (ZIP) archive.
    Corrupt(String),
    /// A wrapped input (`--import-wrapped`) could not be unpacked to a single `.pk3`.
    Unwrap(String),
}

impl fmt::Display for SkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stock => f.write_str("stock W:ET archive (never mirrored)"),
            Self::Denied => f.write_str("excluded by deny-list"),
            Self::InvalidName(name) => write!(f, "name '{name}' is not a valid <mod>/<file>.pk3"),
            Self::TooLarge(size) => write!(f, "{size} bytes exceeds the download size limit"),
            Self::Corrupt(reason) => write!(f, "corrupt archive: {reason}"),
            Self::Unwrap(reason) => write!(f, "cannot unwrap: {reason}"),
        }
    }
}

/// Outcome of [`crate::pack`].
#[derive(Debug, Default)]
pub struct PackReport {
    /// The index that was written.
    pub index: MirrorIndex,
    /// SHA-256 of objects placed in this run.
    pub added: Vec<String>,
    /// Objects already present (incremental run).
    pub reused: usize,
    /// Inputs that were not mirrored.
    pub skipped: Vec<(PathBuf, SkipReason)>,
    /// 32-bit `Com_BlockChecksum` values shared by different files (all entries kept).
    pub collisions: Vec<(i32, Vec<MirrorEntry>)>,
    /// SHA-256 of every object file deleted by [`PackOptions::prune`] (including stale
    /// encodings of paks that are still indexed).
    pub pruned: Vec<String>,
    /// Whether `index.tsv` / `index.tsv.gz` changed on disk.
    pub index_changed: bool,
}

/// Fatal packing errors.
#[derive(Debug, thiserror::Error)]
pub enum PackError {
    /// Filesystem error on `path`.
    #[error("{path}: {source}")]
    Io {
        /// Path being read or written.
        path: PathBuf,
        /// Underlying error.
        #[source]
        source: io::Error,
    },
    /// Invalid options.
    #[error("{0}")]
    Invalid(String),
}

pub(crate) fn io_err(path: &Path) -> impl FnOnce(io::Error) -> PackError + '_ {
    move |source| PackError::Io {
        path: path.to_path_buf(),
        source,
    }
}
