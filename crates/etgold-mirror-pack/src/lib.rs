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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use etgold_vfs::{
    DEFAULT_MAX_DOWNLOAD_BYTES, MIRROR_INDEX_GZ, MIRROR_INDEX_TSV, MirrorEncoding, MirrorEntry,
    MirrorIndex, VfsError, encode_object, inspect_pk3, is_sha256_hex, is_stock_pak,
    parse_object_name, sanitize_download_path, unwrap_pk3_archive,
};

/// `--compress auto` keeps a compressed object only when it is at least this many percent
/// smaller than the raw `.pk3`.
pub const AUTO_MIN_SAVING_PERCENT: u64 = 5;

/// Hidden scratch directory below the output used while unwrapping `--import-wrapped` inputs.
const IMPORT_STAGING_DIR: &str = ".mirror-pack-import";

/// Input suffixes accepted by [`PackOptions::import_wrapped`] (case-insensitive).
const WRAPPED_SUFFIXES: [&str; 4] = [".gz", ".zst", ".xz", ".zip"];

const XZ_UNSUPPORTED: &str = "xz is not supported by this build (no xz encoder or decoder \
                              in the dependency graph); use gzip, zstd or auto";

/// How new objects are compressed (`--compress`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CompressMode {
    /// Plain `<sha256>.pk3` objects (readable by every client, including #221 builds).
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
    fn allows(self, encoding: &MirrorEncoding) -> bool {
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

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> PackError + '_ {
    move |source| PackError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// One input `.pk3` (or wrapped `.pk3` with [`PackOptions::import_wrapped`]).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Candidate {
    path: PathBuf,
    canonical: String,
    wrapped: bool,
}

/// Scans the inputs, writes missing objects and a deterministic index.
///
/// Byte-identical archives are stored once but keep one index entry per canonical name;
/// different files sharing a 32-bit checksum are all kept (and reported as collisions).
/// Existing objects are reused, and the index files are only rewritten when they change, so
/// incremental runs and `rsync` / `rclone sync` stay cheap. Each object is stored as
/// `<sha256>.pk3` or, depending on [`PackOptions::compress`], `<sha256>.pk3.gz` /
/// `<sha256>.pk3.zst`; its encoding and transfer size are recorded in the index.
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
    let staging = output.join(IMPORT_STAGING_DIR);
    let _ = fs::remove_dir_all(&staging);

    let mut candidates = Vec::new();
    for input in &options.inputs {
        let meta = fs::metadata(input).map_err(io_err(input))?;
        if meta.is_file() {
            if let Some((file, wrapped)) = input_pk3_name(input, options.import_wrapped) {
                candidates.push(Candidate {
                    path: input.clone(),
                    canonical: format!("{flat_mod}/{file}"),
                    wrapped,
                });
            }
        } else {
            let scan = Scan {
                flat_mod,
                output: &output,
                import_wrapped: options.import_wrapped,
            };
            scan_dir(input, None, &scan, &mut candidates)?;
        }
    }
    candidates.sort();

    let mut report = PackReport::default();
    let result = collect_and_place(options, &output, &staging, candidates, &mut report);
    let _ = fs::remove_dir_all(&staging);
    result?;

    if options.prune {
        let current: HashSet<String> = report
            .index
            .entries()
            .iter()
            .map(MirrorEntry::object_name)
            .collect();
        let mut stale = Vec::new();
        for item in fs::read_dir(&output).map_err(io_err(&output))? {
            let item = item.map_err(io_err(&output))?;
            let name = item.file_name().to_string_lossy().into_owned();
            if let Some((sha, _)) = parse_object_name(&name)
                && !current.contains(&name)
            {
                stale.push((name, sha, item.path()));
            }
        }
        stale.sort();
        for (_, sha, path) in stale {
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

/// Fingerprints every candidate, places missing objects and fills `report.index`.
fn collect_and_place(
    options: &PackOptions,
    output: &Path,
    staging: &Path,
    candidates: Vec<Candidate>,
    report: &mut PackReport,
) -> Result<(), PackError> {
    let mut entries = Vec::new();
    let mut sources: BTreeMap<String, PathBuf> = BTreeMap::new();
    for (n, candidate) in candidates.into_iter().enumerate() {
        let Candidate {
            path,
            mut canonical,
            wrapped,
        } = candidate;
        if is_stock_pak(&canonical) {
            report.skipped.push((path, SkipReason::Stock));
            continue;
        }
        let mut source = path.clone();
        if wrapped {
            fs::create_dir_all(staging).map_err(io_err(staging))?;
            let staged = staging.join(format!("{n}.pk3"));
            match unwrap_pk3_archive(&path, &staged, options.max_bytes) {
                Ok(unwrapped) => {
                    if let Some(file) = unwrapped.inner_name.as_deref().and_then(pk3_name) {
                        canonical = replace_file_name(&canonical, &file);
                    }
                    source = staged;
                }
                Err(err) => {
                    report
                        .skipped
                        .push((path, SkipReason::Unwrap(err.to_string())));
                    continue;
                }
            }
            if is_stock_pak(&canonical) {
                report.skipped.push((path, SkipReason::Stock));
                continue;
            }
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
        let size = fs::metadata(&source).map_err(io_err(&source))?.len();
        if size > options.max_bytes {
            report.skipped.push((path, SkipReason::TooLarge(size)));
            continue;
        }
        let print = match inspect_pk3(&source) {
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
        sources.entry(print.sha256.clone()).or_insert(source);
        entries.push(MirrorEntry {
            checksum: print.checksum,
            sha256: print.sha256,
            size: print.size,
            canonical_name: canonical,
            encoding: MirrorEncoding::Identity,
            transfer_size: None,
        });
    }

    let previous = previous_encodings(output);
    let mut stored: HashMap<String, (MirrorEncoding, Option<u64>)> = HashMap::new();
    for entry in MirrorIndex::from_entries(entries.clone()).entries() {
        if stored.contains_key(&entry.sha256) {
            continue;
        }
        let source = &sources[&entry.sha256];
        let reused = existing_object(output, entry, options.compress, previous.get(&entry.sha256));
        let placed = match reused {
            Some(placed) => {
                report.reused += 1;
                placed
            }
            None => {
                // Staged (unwrapped) sources are deleted afterwards, so never link to them.
                let mode = if source.starts_with(staging) {
                    LinkMode::Copy
                } else {
                    options.mode
                };
                let placed = store_object(source, output, entry, options.compress, mode)?;
                report.added.push(entry.sha256.clone());
                placed
            }
        };
        stored.insert(entry.sha256.clone(), placed);
    }

    report.index = MirrorIndex::from_entries(entries.into_iter().map(|entry| {
        let (encoding, transfer_size) = stored[&entry.sha256].clone();
        MirrorEntry {
            encoding,
            transfer_size,
            ..entry
        }
    }));
    report.collisions = report
        .index
        .collisions()
        .into_iter()
        .map(|(checksum, group)| (checksum, group.into_iter().cloned().collect()))
        .collect();
    Ok(())
}

/// Encodings recorded by the index of a previous run (`sha256 -> encoding`).
fn previous_encodings(output: &Path) -> HashMap<String, MirrorEncoding> {
    let Ok(bytes) = fs::read(output.join(MIRROR_INDEX_TSV)) else {
        return HashMap::new();
    };
    let Ok(index) = MirrorIndex::parse(&bytes) else {
        return HashMap::new();
    };
    index
        .entries()
        .iter()
        .map(|e| (e.sha256.clone(), e.encoding.clone()))
        .collect()
}

/// Encoding and transfer size for an object as stored in the index.
fn stored_as(encoding: MirrorEncoding, len: u64) -> (MirrorEncoding, Option<u64>) {
    match encoding {
        MirrorEncoding::Identity => (MirrorEncoding::Identity, None),
        other => (other, Some(len)),
    }
}

/// An object for `entry` already in `output` that `mode` may keep. With `auto`, only the
/// encoding the previous index chose is reused (so incremental runs never recompress).
fn existing_object(
    output: &Path,
    entry: &MirrorEntry,
    mode: CompressMode,
    previous: Option<&MirrorEncoding>,
) -> Option<(MirrorEncoding, Option<u64>)> {
    let wanted = match mode {
        CompressMode::None => MirrorEncoding::Identity,
        CompressMode::Gzip => MirrorEncoding::Gzip,
        CompressMode::Zstd => MirrorEncoding::Zstd,
        CompressMode::Auto => previous.filter(|e| mode.allows(e))?.clone(),
    };
    let object = MirrorEntry {
        encoding: wanted.clone(),
        ..entry.clone()
    };
    let meta = fs::metadata(output.join(object.object_name())).ok()?;
    let identity = wanted == MirrorEncoding::Identity;
    let valid = meta.is_file() && meta.len() > 0 && (!identity || meta.len() == entry.size);
    valid.then(|| stored_as(wanted, meta.len()))
}

/// Writes the object for `entry` (from the `.pk3` at `source`) as `mode` asks.
fn store_object(
    source: &Path,
    output: &Path,
    entry: &MirrorEntry,
    compress: CompressMode,
    mode: LinkMode,
) -> Result<(MirrorEncoding, Option<u64>), PackError> {
    let candidates = match compress {
        CompressMode::None => Vec::new(),
        CompressMode::Gzip => vec![MirrorEncoding::Gzip],
        CompressMode::Zstd => vec![MirrorEncoding::Zstd],
        CompressMode::Auto => vec![MirrorEncoding::Gzip, MirrorEncoding::Zstd],
    };
    let inner_name = entry.canonical_name.rsplit('/').next().unwrap_or("pak.pk3");
    let mut best: Option<(u64, MirrorEncoding, PathBuf)> = None;
    for encoding in &candidates {
        let object = MirrorEntry {
            encoding: encoding.clone(),
            ..entry.clone()
        };
        let tmp = temp_sibling(&output.join(object.object_name()));
        let len = encode_object(source, encoding, inner_name, &tmp).map_err(|err| {
            let _ = fs::remove_file(&tmp);
            vfs_err(&tmp, err)
        })?;
        let saves_enough =
            len.saturating_mul(100) <= entry.size.saturating_mul(100 - AUTO_MIN_SAVING_PERCENT);
        let keep = compress != CompressMode::Auto || saves_enough;
        let better = best.as_ref().is_none_or(|(best_len, _, _)| len < *best_len);
        if keep && better {
            if let Some((_, _, old)) = best.take() {
                let _ = fs::remove_file(old);
            }
            best = Some((len, encoding.clone(), tmp));
        } else {
            let _ = fs::remove_file(&tmp);
        }
    }
    match best {
        Some((len, encoding, tmp)) => {
            let object = MirrorEntry {
                encoding: encoding.clone(),
                ..entry.clone()
            };
            let dest = output.join(object.object_name());
            fs::rename(&tmp, &dest).map_err(|source| {
                let _ = fs::remove_file(&tmp);
                PackError::Io { path: dest, source }
            })?;
            Ok(stored_as(encoding, len))
        }
        None => {
            place_object(source, &output.join(entry.object_name()), mode)?;
            Ok((MirrorEncoding::Identity, None))
        }
    }
}

fn vfs_err(path: &Path, err: VfsError) -> PackError {
    let source = match err {
        VfsError::Io(source) => source,
        other => io::Error::other(other.to_string()),
    };
    PackError::Io {
        path: path.to_path_buf(),
        source,
    }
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

/// [`pk3_file_name`] of the last component of a ZIP entry name.
fn pk3_name(entry_name: &str) -> Option<String> {
    let file = entry_name.rsplit(['/', '\\']).next()?;
    pk3_file_name(Path::new(file))
}

/// `<stem>.pk3` for a wrapped input: `x.pk3.gz`, `x.gz`, `x.zst`, `x.xz`, `x.zip`, ...
fn wrapped_pk3_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let lower = name.to_ascii_lowercase();
    let suffix = WRAPPED_SUFFIXES.iter().find(|s| lower.ends_with(*s))?;
    let stem = &name[..name.len() - suffix.len()];
    let stem = match stem.len().checked_sub(4) {
        Some(cut) if stem[cut..].eq_ignore_ascii_case(".pk3") => &stem[..cut],
        _ => stem,
    };
    (!stem.is_empty() && !stem.starts_with('.')).then(|| format!("{stem}.pk3"))
}

/// The `<file>.pk3` name an input is indexed under and whether it must be unwrapped first.
fn input_pk3_name(path: &Path, import_wrapped: bool) -> Option<(String, bool)> {
    if let Some(file) = pk3_file_name(path) {
        return Some((file, false));
    }
    if !import_wrapped {
        return None;
    }
    wrapped_pk3_name(path).map(|file| (file, true))
}

fn replace_file_name(canonical: &str, file: &str) -> String {
    match canonical.rsplit_once('/') {
        Some((dir, _)) => format!("{dir}/{file}"),
        None => file.to_owned(),
    }
}

/// Settings shared by the recursive directory scan.
struct Scan<'a> {
    flat_mod: &'a str,
    output: &'a Path,
    import_wrapped: bool,
}

/// Recursively collects candidates; the mod folder is the parent directory (`flat_mod` for
/// files directly inside the input). Hidden entries, symlinked directories and the output
/// directory are skipped.
fn scan_dir(
    dir: &Path,
    mod_dir: Option<&str>,
    scan: &Scan<'_>,
    out: &mut Vec<Candidate>,
) -> Result<(), PackError> {
    if fs::canonicalize(dir).is_ok_and(|real| real == scan.output) {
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
            scan_dir(&path, Some(&name), scan, out)?;
        } else if fs::metadata(&path).is_ok_and(|m| m.is_file())
            && let Some((file, wrapped)) = input_pk3_name(&path, scan.import_wrapped)
        {
            let mod_dir = mod_dir.unwrap_or(scan.flat_mod);
            out.push(Candidate {
                path,
                canonical: format!("{mod_dir}/{file}"),
                wrapped,
            });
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
