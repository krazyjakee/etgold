use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, SystemTime};

use etgold_vfs::{
    MIRROR_INDEX_TSV, MirrorEncoding, MirrorEntry, MirrorIndex, Pk3Fingerprint, inspect_pk3,
    is_stock_pak, sanitize_download_path, unwrap_pk3_archive,
};

use crate::config::{CompressMode, PackError, PackOptions, SkipReason, io_err};

/// Safety margin between an input `.pk3`'s `mtime` and `index.tsv`'s `mtime` required before an
/// incremental run skips re-inspecting an unchanged `(size, mtime)` file.
const RACY_CLEAN_WINDOW: Duration = Duration::from_secs(2);

/// Input suffixes accepted by [`PackOptions::import_wrapped`] (case-insensitive).
const WRAPPED_SUFFIXES: [&str; 4] = [".gz", ".zst", ".xz", ".zip"];

/// One input `.pk3` (or wrapped `.pk3` with [`PackOptions::import_wrapped`]).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Candidate {
    pub(crate) path: PathBuf,
    pub(crate) canonical: String,
    pub(crate) wrapped: bool,
}

/// Shared read-only context passed to parallel inspection workers.
pub(crate) struct InspectContext<'a> {
    pub(crate) options: &'a PackOptions,
    pub(crate) output: &'a Path,
    pub(crate) staging: &'a Path,
    pub(crate) previous: &'a PreviousIndex,
    pub(crate) canonical_counts: &'a HashMap<String, usize>,
}

/// Result of inspecting a single [`Candidate`].
pub(crate) enum CandidateOutcome {
    Skipped(PathBuf, SkipReason),
    Accepted { entry: MirrorEntry, source: PathBuf },
}

/// Metadata loaded from a previous run's `index.tsv` to enable object reuse and incremental
/// `(size, mtime)` skipping.
pub(crate) struct PreviousIndex {
    pub(crate) encodings: HashMap<String, MirrorEncoding>,
    by_canonical: HashMap<String, Option<MirrorEntry>>,
    index_mtime: Option<SystemTime>,
}

impl PreviousIndex {
    pub(crate) fn load(output: &Path) -> Self {
        let index_path = output.join(MIRROR_INDEX_TSV);
        let index_mtime = fs::metadata(&index_path)
            .ok()
            .and_then(|meta| meta.modified().ok());
        let Ok(bytes) = fs::read(&index_path) else {
            return Self {
                encodings: HashMap::new(),
                by_canonical: HashMap::new(),
                index_mtime: None,
            };
        };
        let Ok(index) = MirrorIndex::parse(&bytes) else {
            return Self {
                encodings: HashMap::new(),
                by_canonical: HashMap::new(),
                index_mtime: None,
            };
        };
        let mut encodings = HashMap::with_capacity(index.len());
        let mut by_canonical: HashMap<String, Option<MirrorEntry>> =
            HashMap::with_capacity(index.len());
        for entry in index.entries() {
            encodings.insert(entry.sha256.clone(), entry.encoding.clone());
            let key = entry.canonical_name.to_ascii_lowercase();
            by_canonical
                .entry(key)
                .and_modify(|slot| *slot = None)
                .or_insert_with(|| Some(entry.clone()));
        }
        Self {
            encodings,
            by_canonical,
            index_mtime,
        }
    }
}

fn worker_count(jobs: usize) -> usize {
    if jobs <= 1 {
        return 1;
    }
    std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(jobs)
        .max(1)
}

/// Runs `work` across `items` on a scoped worker pool, returning outputs in input order or the
/// lowest-index error if any item fails.
pub(crate) fn run_indexed_workers<T, R>(
    items: &[T],
    work: impl Fn(usize, &T) -> Result<R, PackError> + Sync,
) -> Result<Vec<R>, PackError>
where
    T: Sync,
    R: Send,
{
    let workers = worker_count(items.len());
    if workers <= 1 {
        return items
            .iter()
            .enumerate()
            .map(|(idx, item)| work(idx, item))
            .collect();
    }

    let next = AtomicUsize::new(0);
    let failed = AtomicBool::new(false);
    let mut indexed: Vec<(usize, R)> = Vec::with_capacity(items.len());
    let mut first_err: Option<(usize, PackError)> = None;

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            handles.push(scope.spawn(|| {
                let mut local = Vec::new();
                loop {
                    if failed.load(Ordering::Relaxed) {
                        break;
                    }
                    let idx = next.fetch_add(1, Ordering::Relaxed);
                    if idx >= items.len() {
                        break;
                    }
                    match work(idx, &items[idx]) {
                        Ok(result) => local.push((idx, result)),
                        Err(err) => {
                            failed.store(true, Ordering::Relaxed);
                            return Err((idx, err));
                        }
                    }
                }
                Ok(local)
            }));
        }
        for handle in handles {
            match handle.join() {
                Ok(Ok(local)) => indexed.extend(local),
                Ok(Err((idx, err))) => {
                    if first_err.as_ref().is_none_or(|(best, _)| idx < *best) {
                        first_err = Some((idx, err));
                    }
                }
                Err(payload) => std::panic::resume_unwind(payload),
            }
        }
    });

    if let Some((_, err)) = first_err {
        return Err(err);
    }
    indexed.sort_by_key(|(idx, _)| *idx);
    Ok(indexed.into_iter().map(|(_, result)| result).collect())
}

pub(crate) fn inspect_candidates_parallel(
    candidates: &[Candidate],
    ctx: &InspectContext<'_>,
) -> Result<Vec<CandidateOutcome>, PackError> {
    run_indexed_workers(candidates, |idx, candidate| {
        inspect_candidate(idx, candidate, ctx)
    })
}

fn inspect_candidate(
    idx: usize,
    candidate: &Candidate,
    ctx: &InspectContext<'_>,
) -> Result<CandidateOutcome, PackError> {
    let path = candidate.path.clone();
    let mut canonical = candidate.canonical.clone();
    if is_stock_pak(&canonical) {
        return Ok(CandidateOutcome::Skipped(path, SkipReason::Stock));
    }
    let mut source = path.clone();
    if candidate.wrapped {
        let staged = ctx.staging.join(format!("{idx}.pk3"));
        match unwrap_pk3_archive(&path, &staged, ctx.options.max_bytes) {
            Ok(unwrapped) => {
                if let Some(file) = unwrapped.inner_name.as_deref().and_then(pk3_name) {
                    canonical = replace_file_name(&canonical, &file);
                }
                source = staged;
            }
            Err(err) => {
                return Ok(CandidateOutcome::Skipped(
                    path,
                    SkipReason::Unwrap(err.to_string()),
                ));
            }
        }
        if is_stock_pak(&canonical) {
            return Ok(CandidateOutcome::Skipped(path, SkipReason::Stock));
        }
    }
    if sanitize_download_path(&canonical).is_err() {
        return Ok(CandidateOutcome::Skipped(
            path,
            SkipReason::InvalidName(canonical),
        ));
    }
    if ctx.options.deny.denies_name(&canonical) {
        return Ok(CandidateOutcome::Skipped(path, SkipReason::Denied));
    }
    let meta = fs::metadata(&source).map_err(io_err(&source))?;
    let size = meta.len();
    if size > ctx.options.max_bytes {
        return Ok(CandidateOutcome::Skipped(path, SkipReason::TooLarge(size)));
    }
    let print = match try_reuse_fingerprint(&canonical, candidate.wrapped, &meta, ctx) {
        Some(reused) => reused,
        None => match inspect_pk3(&source) {
            Ok(print) => print,
            Err(err) => {
                return Ok(CandidateOutcome::Skipped(
                    path,
                    SkipReason::Corrupt(err.to_string()),
                ));
            }
        },
    };
    if ctx.options.deny.denies_sha256(&print.sha256) {
        return Ok(CandidateOutcome::Skipped(path, SkipReason::Denied));
    }
    Ok(CandidateOutcome::Accepted {
        entry: MirrorEntry {
            checksum: print.checksum,
            sha256: print.sha256,
            size: print.size,
            canonical_name: canonical,
            encoding: MirrorEncoding::Identity,
            transfer_size: None,
        },
        source,
    })
}

/// Reuses the previous index's fingerprint when `source` is an unwrapped `.pk3` with matching
/// size, an `mtime` strictly older than `index.tsv` (outside [`RACY_CLEAN_WINDOW`]), a unique
/// canonical name, and an intact object still present in `output`.
fn try_reuse_fingerprint(
    canonical: &str,
    wrapped: bool,
    meta: &fs::Metadata,
    ctx: &InspectContext<'_>,
) -> Option<Pk3Fingerprint> {
    if wrapped {
        return None;
    }
    let index_mtime = ctx.previous.index_mtime?;
    let src_mtime = meta.modified().ok()?;
    let age = index_mtime.duration_since(src_mtime).ok()?;
    if age < RACY_CLEAN_WINDOW {
        return None;
    }
    let lower = canonical.to_ascii_lowercase();
    if ctx.canonical_counts.get(&lower).copied().unwrap_or(0) != 1 {
        return None;
    }
    let prev = ctx.previous.by_canonical.get(&lower)?.as_ref()?;
    if prev.size != meta.len() {
        return None;
    }
    if ctx.options.deny.denies_sha256(&prev.sha256) {
        return None;
    }
    existing_object(ctx.output, prev, ctx.options.compress, Some(&prev.encoding))?;
    Some(Pk3Fingerprint {
        checksum: prev.checksum,
        sha256: prev.sha256.clone(),
        size: prev.size,
    })
}

/// Encoding and transfer size for an object as stored in the index.
pub(crate) fn stored_as(encoding: MirrorEncoding, len: u64) -> (MirrorEncoding, Option<u64>) {
    match encoding {
        MirrorEncoding::Identity => (MirrorEncoding::Identity, None),
        other => (other, Some(len)),
    }
}

/// An object for `entry` already in `output` that `mode` may keep. With `auto`, only the
/// encoding the previous index chose is reused (so incremental runs never recompress).
pub(crate) fn existing_object(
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

/// Collects and sorts all candidate inputs from `options.inputs`.
pub(crate) fn collect_candidates(
    options: &PackOptions,
    flat_mod: &str,
    output: &Path,
) -> Result<Vec<Candidate>, PackError> {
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
                output,
                import_wrapped: options.import_wrapped,
            };
            scan_dir(input, None, &scan, &mut candidates)?;
        }
    }
    candidates.sort();
    Ok(candidates)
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
    let stem = match stem.rsplit_once('.') {
        Some((base, ext)) if ext.eq_ignore_ascii_case("pk3") => base,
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
