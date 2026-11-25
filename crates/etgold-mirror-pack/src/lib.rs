//! `etgold-mirror-pack`: turns directories of `.pk3` archives into the flat, content-addressed
//! community mirror layout consumed by ETGold's mirror fallback (`cl_mirrorURLs`):
//!
//! ```text
//! <output>/index.tsv
//! <output>/index.tsv.gz
//! <output>/<sha256_hex64>.pk3
//! ```
//!
//! Checksums, the index format and its parser all come from `etgold-vfs`, so a packed mirror is
//! read by the client exactly as it was written. See `docs/mirror-hosting.md`.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use etgold_vfs::{
    DEFAULT_MAX_DOWNLOAD_BYTES, MIRROR_INDEX_GZ, MIRROR_INDEX_TSV, MirrorEntry, MirrorIndex,
    inspect_pk3, is_sha256_hex, is_stock_pak, sanitize_download_path,
};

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
                list.names.insert(with_pk3_suffix(&item.to_ascii_lowercase()));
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

    fn denies_name(&self, canonical_name: &str) -> bool {
        let lower = canonical_name.to_ascii_lowercase();
        let file = lower.rsplit('/').next().unwrap_or(&lower);
        self.names.contains(&lower) || self.names.contains(file)
    }

    fn denies_sha256(&self, sha256: &str) -> bool {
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
}

impl fmt::Display for SkipReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Stock => f.write_str("stock W:ET archive (never mirrored)"),
            Self::Denied => f.write_str("excluded by deny-list"),
            Self::InvalidName(name) => write!(f, "name '{name}' is not a valid <mod>/<file>.pk3"),
            Self::TooLarge(size) => write!(f, "{size} bytes exceeds the download size limit"),
            Self::Corrupt(reason) => write!(f, "corrupt archive: {reason}"),
        }
    }
}

/// Outcome of [`pack`].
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
    /// Objects deleted by [`PackOptions::prune`].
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

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> PackError + '_ {
    move |source| PackError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Scans the inputs, writes missing `<sha256>.pk3` objects and a deterministic index.
///
/// Byte-identical archives are stored once but keep one index entry per canonical name;
/// different files sharing a 32-bit checksum are all kept (and reported as collisions).
/// Existing objects are reused, and the index files are only rewritten when they change, so
/// incremental runs and `rsync` / `rclone sync` stay cheap.
pub fn pack(options: &PackOptions) -> Result<PackReport, PackError> {
    if options.inputs.is_empty() {
        return Err(PackError::Invalid("no input directories given".to_owned()));
    }
    let flat_mod = options.flat_mod.trim();
    if sanitize_download_path(&format!("{flat_mod}/probe.pk3")).is_err() {
        return Err(PackError::Invalid(format!(
            "invalid flat mod folder '{flat_mod}'"
        )));
    }
    fs::create_dir_all(&options.output).map_err(io_err(&options.output))?;
    let output = fs::canonicalize(&options.output).map_err(io_err(&options.output))?;

    let mut candidates = Vec::new();
    for input in &options.inputs {
        let meta = fs::metadata(input).map_err(io_err(input))?;
        if meta.is_file() {
            if let Some(file) = pk3_file_name(input) {
                candidates.push((input.clone(), format!("{flat_mod}/{file}")));
            }
        } else {
            scan_dir(input, None, flat_mod, &output, &mut candidates)?;
        }
    }
    candidates.sort();

    let mut report = PackReport::default();
    let mut entries = Vec::new();
    let mut sources: BTreeMap<String, PathBuf> = BTreeMap::new();
    for (path, canonical) in candidates {
        if is_stock_pak(&canonical) {
            report.skipped.push((path, SkipReason::Stock));
            continue;
        }
        if sanitize_download_path(&canonical).is_err() {
            report
                .skipped
                .push((path, SkipReason::InvalidName(canonical)));
            continue;
        }
        if options.deny.denies_name(&canonical) {
            report.skipped.push((path, SkipReason::Denied));
            continue;
        }
        let size = fs::metadata(&path).map_err(io_err(&path))?.len();
        if size > options.max_bytes {
            report.skipped.push((path, SkipReason::TooLarge(size)));
            continue;
        }
        let print = match inspect_pk3(&path) {
            Ok(print) => print,
            Err(err) => {
                report
                    .skipped
                    .push((path, SkipReason::Corrupt(err.to_string())));
                continue;
            }
        };
        if options.deny.denies_sha256(&print.sha256) {
            report.skipped.push((path, SkipReason::Denied));
            continue;
        }
        sources.entry(print.sha256.clone()).or_insert(path);
        entries.push(MirrorEntry {
            checksum: print.checksum,
            sha256: print.sha256,
            size: print.size,
            canonical_name: canonical,
        });
    }

    report.index = MirrorIndex::from_entries(entries);
    report.collisions = report
        .index
        .collisions()
        .into_iter()
        .map(|(checksum, group)| (checksum, group.into_iter().cloned().collect()))
        .collect();

    let mut objects = BTreeSet::new();
    for entry in report.index.entries() {
        if !objects.insert(entry.sha256.clone()) {
            continue;
        }
        let dest = output.join(entry.object_name());
        let present = fs::metadata(&dest).is_ok_and(|m| m.is_file() && m.len() == entry.size);
        if present {
            report.reused += 1;
            continue;
        }
        let source = &sources[&entry.sha256];
        place_object(source, &dest, options.mode)?;
        report.added.push(entry.sha256.clone());
    }

    if options.prune {
        let mut stale = Vec::new();
        for item in fs::read_dir(&output).map_err(io_err(&output))? {
            let item = item.map_err(io_err(&output))?;
            let name = item.file_name().to_string_lossy().into_owned();
            if let Some(sha) = name.strip_suffix(".pk3")
                && is_sha256_hex(sha)
                && !objects.contains(sha)
            {
                stale.push((sha.to_owned(), item.path()));
            }
        }
        stale.sort();
        for (sha, path) in stale {
            fs::remove_file(&path).map_err(io_err(&path))?;
            report.pruned.push(sha);
        }
    }

    let tsv = report.index.to_tsv();
    let gz = report
        .index
        .to_tsv_gz()
        .map_err(io_err(&output.join(MIRROR_INDEX_GZ)))?;
    let changed_tsv = write_if_changed(&output.join(MIRROR_INDEX_TSV), tsv.as_bytes())?;
    let changed_gz = write_if_changed(&output.join(MIRROR_INDEX_GZ), &gz)?;
    report.index_changed = changed_tsv || changed_gz;
    Ok(report)
}

/// `<stem>.pk3` (extension lowercased) when `path` names a `.pk3` file.
fn pk3_file_name(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_str()?;
    if !ext.eq_ignore_ascii_case("pk3") {
        return None;
    }
    let stem = path.file_stem()?.to_str()?;
    Some(format!("{stem}.pk3"))
}

/// Recursively collects `(path, <mod>/<file>.pk3)`; the mod folder is the parent directory
/// (`flat_mod` for files directly inside the input). Hidden entries, symlinked directories and
/// the output directory are skipped.
fn scan_dir(
    dir: &Path,
    mod_dir: Option<&str>,
    flat_mod: &str,
    output: &Path,
    out: &mut Vec<(PathBuf, String)>,
) -> Result<(), PackError> {
    if fs::canonicalize(dir).is_ok_and(|real| real == output) {
        return Ok(());
    }
    let mut items = fs::read_dir(dir)
        .map_err(io_err(dir))?
        .collect::<Result<Vec<_>, _>>()
        .map_err(io_err(dir))?;
    items.sort_by_key(fs::DirEntry::file_name);
    for item in items {
        let path = item.path();
        let name = item.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let file_type = item.file_type().map_err(io_err(&path))?;
        if file_type.is_dir() {
            scan_dir(&path, Some(&name), flat_mod, output, out)?;
        } else if fs::metadata(&path).is_ok_and(|m| m.is_file())
            && let Some(file) = pk3_file_name(&path)
        {
            out.push((path, format!("{}/{file}", mod_dir.unwrap_or(flat_mod))));
        }
    }
    Ok(())
}

fn temp_sibling(dest: &Path) -> PathBuf {
    let mut tmp = dest.as_os_str().to_os_string();
    tmp.push(".tmp");
    PathBuf::from(tmp)
}

/// Places `source` at `dest` via a temporary sibling and an atomic rename.
fn place_object(source: &Path, dest: &Path, mode: LinkMode) -> Result<(), PackError> {
    let tmp = temp_sibling(dest);
    let _ = fs::remove_file(&tmp);
    let placed = match mode {
        LinkMode::Copy => fs::copy(source, &tmp).map(|_| ()),
        LinkMode::Hardlink => fs::hard_link(source, &tmp),
        LinkMode::Symlink => fs::canonicalize(source).and_then(|real| symlink_file(&real, &tmp)),
    };
    placed
        .and_then(|()| fs::rename(&tmp, dest))
        .map_err(|source| {
            let _ = fs::remove_file(&tmp);
            PackError::Io {
                path: dest.to_path_buf(),
                source,
            }
        })
}

#[cfg(unix)]
fn symlink_file(target: &Path, link: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn symlink_file(target: &Path, link: &Path) -> io::Result<()> {
    std::os::windows::fs::symlink_file(target, link)
}

#[cfg(not(any(unix, windows)))]
fn symlink_file(_target: &Path, _link: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "symlinks are not supported on this platform",
    ))
}

/// Writes `data` to `path` (atomically) unless it already holds exactly these bytes.
fn write_if_changed(path: &Path, data: &[u8]) -> Result<bool, PackError> {
    if fs::read(path).is_ok_and(|existing| existing == data) {
        return Ok(false);
    }
    let tmp = temp_sibling(path);
    fs::write(&tmp, data)
        .and_then(|()| fs::rename(&tmp, path))
        .map_err(|source| {
            let _ = fs::remove_file(&tmp);
            PackError::Io {
                path: path.to_path_buf(),
                source,
            }
        })?;
    Ok(true)
}
