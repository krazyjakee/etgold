use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use etgold_vfs::codec::probe_pk3_compressibility;
use etgold_vfs::{
    MIRROR_INDEX_GZ, MIRROR_INDEX_TSV, MirrorEncoding, MirrorEntry, MirrorIndex, VfsError,
    encode_object, parse_object_name, sanitize_download_path,
};

use crate::config::{
    AUTO_MIN_SAVING_PERCENT, CompressMode, LinkMode, PackError, PackOptions, PackReport, io_err,
};
use crate::index::{
    Candidate, CandidateOutcome, InspectContext, PreviousIndex, collect_candidates,
    existing_object, inspect_candidates_parallel, run_indexed_workers, stored_as,
};

/// Hidden scratch directory below the output used while unwrapping `--import-wrapped` inputs.
const IMPORT_STAGING_DIR: &str = ".mirror-pack-import";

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

    let candidates = collect_candidates(options, flat_mod, &output)?;
    let mut report = PackReport::default();
    let result = collect_and_place(options, &output, &staging, candidates, &mut report);
    let _ = fs::remove_dir_all(&staging);
    result?;

    if options.prune {
        prune_stale_objects(&output, &mut report)?;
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

fn prune_stale_objects(output: &Path, report: &mut PackReport) -> Result<(), PackError> {
    let current: HashSet<String> = report
        .index
        .entries()
        .iter()
        .map(MirrorEntry::object_name)
        .collect();
    let mut stale = Vec::new();
    for item in fs::read_dir(output).map_err(io_err(output))? {
        let item = item.map_err(io_err(output))?;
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
    Ok(())
}

/// Fingerprints every candidate in parallel, places missing objects in parallel and fills
/// `report.index`, preserving exact deterministic output ordering.
fn collect_and_place(
    options: &PackOptions,
    output: &Path,
    staging: &Path,
    candidates: Vec<Candidate>,
    report: &mut PackReport,
) -> Result<(), PackError> {
    let previous = PreviousIndex::load(output);
    let mut canonical_counts: HashMap<String, usize> = HashMap::with_capacity(candidates.len());
    let mut has_wrapped = false;
    for candidate in &candidates {
        *canonical_counts
            .entry(candidate.canonical.to_ascii_lowercase())
            .or_insert(0) += 1;
        has_wrapped |= candidate.wrapped;
    }
    if has_wrapped {
        fs::create_dir_all(staging).map_err(io_err(staging))?;
    }

    let ctx = InspectContext {
        options,
        output,
        staging,
        previous: &previous,
        canonical_counts: &canonical_counts,
    };
    let outcomes = inspect_candidates_parallel(&candidates, &ctx)?;

    let mut entries = Vec::new();
    let mut sources: BTreeMap<String, PathBuf> = BTreeMap::new();
    for outcome in outcomes {
        match outcome {
            CandidateOutcome::Skipped(path, reason) => report.skipped.push((path, reason)),
            CandidateOutcome::Accepted { entry, source } => {
                sources.entry(entry.sha256.clone()).or_insert(source);
                entries.push(entry);
            }
        }
    }

    let mut stored: HashMap<String, (MirrorEncoding, Option<u64>)> = HashMap::new();
    let mut scheduled: HashSet<String> = HashSet::new();
    let mut to_place: Vec<(MirrorEntry, PathBuf)> = Vec::new();
    for entry in MirrorIndex::from_entries(entries.clone()).entries() {
        if !scheduled.insert(entry.sha256.clone()) {
            continue;
        }
        let reused = existing_object(
            output,
            entry,
            options.compress,
            previous.encodings.get(&entry.sha256),
        );
        match reused {
            Some(placed) => {
                report.reused += 1;
                stored.insert(entry.sha256.clone(), placed);
            }
            None => {
                let source = sources[&entry.sha256].clone();
                to_place.push((entry.clone(), source));
            }
        }
    }

    let placed_objects = place_objects_parallel(&to_place, options, output, staging)?;
    for (sha256, placed) in placed_objects {
        report.added.push(sha256.clone());
        stored.insert(sha256, placed);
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

type PlacedObject = (String, (MirrorEncoding, Option<u64>));

fn place_objects_parallel(
    to_place: &[(MirrorEntry, PathBuf)],
    options: &PackOptions,
    output: &Path,
    staging: &Path,
) -> Result<Vec<PlacedObject>, PackError> {
    run_indexed_workers(to_place, |_, (entry, source)| {
        // Staged (unwrapped) sources are deleted afterwards, so never link to them.
        let mode = if source.starts_with(staging) {
            LinkMode::Copy
        } else {
            options.mode
        };
        let placed = store_object(source, output, entry, options.compress, mode)?;
        Ok((entry.sha256.clone(), placed))
    })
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
        CompressMode::Auto => {
            if probe_pk3_compressibility(source, AUTO_MIN_SAVING_PERCENT)
                .map_err(|err| vfs_err(source, err))?
            {
                vec![MirrorEncoding::Gzip, MirrorEncoding::Zstd]
            } else {
                Vec::new()
            }
        }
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
