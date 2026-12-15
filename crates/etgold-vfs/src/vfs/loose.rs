//! Case-insensitive loose-file indexing, lookup, and directory walking.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use crate::path::DLCACHE_DIR;

use super::DirLayer;
use super::list::matches_dir_and_ext;

/// Maximum directory nesting depth visited when indexing or walking loose directories.
const MAX_LOOSE_WALK_DEPTH: usize = 32;

/// Result of recursively scanning a loose game directory root at mount time.
pub(super) struct LooseDirIndex {
    pub(super) files: HashMap<String, PathBuf>,
    pub(super) subdirs: HashMap<String, Vec<String>>,
    pub(super) pk3_paths: Vec<PathBuf>,
}

/// Recursively indexes loose files and subdirectories beneath `game_path` at mount time while
/// collecting top-level `.pk3` archive paths.
///
/// - Top-level `.pk3` files (including symlinks to `.pk3` files) are collected into `pk3_paths`.
/// - Loose indexing skips symlinks (preventing symlink cycles), top-level `dlcache/`, and
///   top-level `.pk3` / `.pk3.tmp` files.
/// - Recursion depth is capped at [`MAX_LOOSE_WALK_DEPTH`], and unreadable subdirectories are
///   skipped with a warning rather than aborting mount or panicking.
pub(super) fn index_loose_dir(game_path: &Path) -> Result<LooseDirIndex, std::io::Error> {
    let mut files: HashMap<String, PathBuf> = HashMap::new();
    let mut subdirs_sets: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut pk3_paths: Vec<PathBuf> = Vec::new();

    for entry in fs::read_dir(game_path)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => {
                tracing::warn!(
                    dir = %game_path.display(),
                    error = %err,
                    "skipping unreadable directory entry during loose VFS index"
                );
                continue;
            }
        };
        let path = entry.path();
        if super::is_pk3_file(&path) {
            pk3_paths.push(path);
            continue;
        }
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let lower_name = name.to_ascii_lowercase();
        if file_type.is_dir() {
            // Skip quarantined downloads and client-generated output/cache directories that are
            // never read as loose VFS assets (avoids walking thousands of screenshots/cache files
            // synchronously during startup mount).
            if matches!(
                lower_name.as_str(),
                DLCACHE_DIR | "cache" | "etgold_cache" | "screenshots" | "videos" | "crash"
            ) {
                continue;
            }
            subdirs_sets
                .entry(String::new())
                .or_default()
                .insert(lower_name.clone());
            walk_index_loose_dir(&path, &lower_name, 1, &mut files, &mut subdirs_sets);
        } else if file_type.is_file() {
            if lower_name.ends_with(".pk3") || lower_name.ends_with(".pk3.tmp") {
                continue;
            }
            insert_loose_file(&mut files, lower_name, path);
        }
    }

    let subdirs = subdirs_sets
        .into_iter()
        .map(|(parent, children)| (parent, children.into_iter().collect()))
        .collect();
    Ok(LooseDirIndex {
        files,
        subdirs,
        pk3_paths,
    })
}

fn walk_index_loose_dir(
    disk_dir: &Path,
    vfs_prefix: &str,
    depth: usize,
    files: &mut HashMap<String, PathBuf>,
    subdirs: &mut HashMap<String, BTreeSet<String>>,
) {
    if depth >= MAX_LOOSE_WALK_DEPTH {
        tracing::warn!(
            dir = %disk_dir.display(),
            max_depth = MAX_LOOSE_WALK_DEPTH,
            "skipping loose directory indexing beyond maximum recursion depth"
        );
        return;
    }
    let entries = match fs::read_dir(disk_dir) {
        Ok(entries) => entries,
        Err(err) => {
            tracing::warn!(
                dir = %disk_dir.display(),
                error = %err,
                "skipping unreadable loose subdirectory during VFS mount"
            );
            return;
        }
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let lower_name = name.to_ascii_lowercase();
        let vfs_path = format!("{vfs_prefix}/{lower_name}");
        let path = entry.path();
        if file_type.is_dir() {
            subdirs
                .entry(vfs_prefix.to_owned())
                .or_default()
                .insert(lower_name);
            walk_index_loose_dir(&path, &vfs_path, depth + 1, files, subdirs);
        } else if file_type.is_file() {
            insert_loose_file(files, vfs_path, path);
        }
    }
}

fn insert_loose_file(files: &mut HashMap<String, PathBuf>, vfs_path: String, path: PathBuf) {
    match files.entry(vfs_path) {
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(path);
        }
        std::collections::hash_map::Entry::Occupied(mut slot) => {
            // Deterministic tie-breaking if a case-sensitive filesystem has two entries differing
            // only in ASCII case: prefer exact lowercase filename match, then lexicographical path.
            let replace = {
                let key = slot.key();
                let new_exact = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| key.ends_with(n));
                let old_exact = slot
                    .get()
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| key.ends_with(n));
                (new_exact && !old_exact) || (new_exact == old_exact && path < *slot.get())
            };
            if replace {
                slot.insert(path);
            }
        }
    }
}

/// Returns `true` for root-level `.pk3`/`.pk3.tmp` archives and quarantined `dlcache/` paths that
/// must never resolve as loose VFS files.
#[inline]
fn is_excluded_loose_path(normalized_path: &str) -> bool {
    if !normalized_path.contains('/')
        && (normalized_path.ends_with(".pk3") || normalized_path.ends_with(".pk3.tmp"))
    {
        return true;
    }
    normalized_path == DLCACHE_DIR
        || normalized_path
            .strip_prefix(DLCACHE_DIR)
            .is_some_and(|rest| rest.starts_with('/'))
}

/// Resolve a normalized lowercase VFS path inside a loose directory layer.
///
/// Queries the mount-time recursive index in `O(1)` with zero syscalls. Non-home directories
/// (`base_path`) are read-only and never invoke `stat` or `fs::read_dir` on misses; only
/// `fs_homepath` directories fall back to live filesystem lookups for runtime-written files
/// (such as `.cfg` scripts written by `writeconfig`).
/// Returns `true` if `path` exists as a regular file without following symlinks.
#[inline]
fn is_regular_file_nofollow(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
}

/// Returns `true` if `path` exists as a real directory without following symlinks.
#[inline]
fn is_dir_nofollow(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

/// Static game-asset top-level directories that are never created at runtime inside `fs_homepath`.
/// If absent at mount time, loose misses under these prefixes short-circuit in O(1) without any
/// `lstat` syscalls, while root-level files (e.g. `runtime.cfg`) and runtime-mutable trees
/// (`profiles/`, `demos/`, etc.) continue probing live.
#[inline]
fn is_static_asset_top_dir(dir: &str) -> bool {
    matches!(
        dir,
        "textures"
            | "models"
            | "sound"
            | "scripts"
            | "maps"
            | "gfx"
            | "levelshots"
            | "sprites"
            | "icons"
            | "ui"
            | "weapons"
            | "animations"
            | "botfiles"
            | "video"
            | "fonts"
            | "materials"
            | "particles"
            | "shaders"
            | "env"
    )
}

/// Verify that no intermediate component between `root` and `rel` is a symlink and that the final
/// target satisfies `expect_dir`, returning the joined path in a single allocation on success.
fn no_symlink_in_rel(root: &Path, rel: &str, expect_dir: bool) -> Option<PathBuf> {
    let mut current = root.to_path_buf();
    let mut parts = rel.split('/').peekable();
    while let Some(part) = parts.next() {
        current.push(part);
        let is_last = parts.peek().is_none();
        let ok = if is_last && !expect_dir {
            is_regular_file_nofollow(&current)
        } else {
            is_dir_nofollow(&current)
        };
        if !ok {
            return None;
        }
    }
    Some(current)
}

pub(super) fn resolve_loose_file<'a>(
    dir: &'a DirLayer,
    normalized_path: &str,
) -> Option<Cow<'a, Path>> {
    if let Some(path) = dir.files.get(normalized_path) {
        return Some(Cow::Borrowed(path.as_path()));
    }
    if !dir.tier.is_home_dir() || is_excluded_loose_path(normalized_path) {
        return None;
    }
    if let Some((top_dir, _)) = normalized_path.split_once('/')
        && is_static_asset_top_dir(top_dir)
        && !dir.existing_top_dirs.contains(top_dir)
    {
        return None;
    }
    if let Some(direct) = no_symlink_in_rel(&dir.root, normalized_path, false) {
        return Some(Cow::Owned(direct));
    }
    if normalized_path.ends_with(".cfg")
        && let Some(found) = resolve_loose_file_ci(&dir.root, normalized_path)
    {
        return Some(Cow::Owned(found));
    }
    None
}

fn resolve_loose_file_ci(root: &Path, normalized_path: &str) -> Option<PathBuf> {
    let mut current = root.to_path_buf();
    let mut segments = normalized_path.split('/').peekable();
    while let Some(segment) = segments.next() {
        let is_last = segments.peek().is_none();
        let exact = current.join(segment);
        if (is_last && is_regular_file_nofollow(&exact)) || (!is_last && is_dir_nofollow(&exact)) {
            current = exact;
            continue;
        }
        if !current.is_dir() {
            return None;
        }
        let entries = fs::read_dir(&current).ok()?;
        let mut found = None;
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str()
                && name.eq_ignore_ascii_case(segment)
            {
                let p = entry.path();
                if (is_last && is_regular_file_nofollow(&p)) || (!is_last && is_dir_nofollow(&p)) {
                    found = Some(p);
                    break;
                }
            }
        }
        current = found?;
    }
    is_regular_file_nofollow(&current).then_some(current)
}

/// Resolve a normalized VFS directory inside a loose directory root (case-insensitively).
fn resolve_loose_dir(root: &Path, norm_dir: &str) -> Option<PathBuf> {
    if norm_dir.is_empty() {
        return root.is_dir().then(|| root.to_path_buf());
    }
    if let Some(direct) = no_symlink_in_rel(root, norm_dir, true) {
        return Some(direct);
    }

    let mut current = root.to_path_buf();
    for segment in norm_dir.split('/') {
        let entries = fs::read_dir(&current).ok()?;
        let mut found = None;
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str()
                && name.eq_ignore_ascii_case(segment)
                && is_dir_nofollow(&entry.path())
            {
                found = Some(entry.path());
                break;
            }
        }
        current = found?;
    }

    is_dir_nofollow(&current).then_some(current)
}

pub(super) fn collect_loose_dir_files(
    dir: &DirLayer,
    norm_dir: &str,
    norm_ext: Option<&str>,
    recursive: bool,
    out: &mut BTreeSet<String>,
) {
    if !dir.tier.is_home_dir() {
        for path in dir.files.keys() {
            if matches_dir_and_ext(path, norm_dir, norm_ext, recursive) {
                out.insert(path.clone());
            }
        }
        return;
    }
    let Some(start_dir) = resolve_loose_dir(&dir.root, norm_dir) else {
        return;
    };
    walk_loose_dir(&start_dir, norm_dir, norm_ext, recursive, 0, out);
}

pub(super) fn collect_loose_subdirs(dir: &DirLayer, norm_dir: &str, out: &mut BTreeSet<String>) {
    if !dir.tier.is_home_dir() {
        if let Some(children) = dir.subdirs.get(norm_dir) {
            out.extend(children.iter().cloned());
        }
        return;
    }
    let Some(start_dir) = resolve_loose_dir(&dir.root, norm_dir) else {
        return;
    };
    let entries = match fs::read_dir(&start_dir) {
        Ok(entries) => entries,
        Err(err) => {
            tracing::warn!(
                dir = %start_dir.display(),
                error = %err,
                "skipping unreadable loose directory during subdir listing"
            );
            return;
        }
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() || !file_type.is_dir() {
            continue;
        }
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let lower_name = name.to_ascii_lowercase();
        if norm_dir.is_empty() && lower_name == DLCACHE_DIR {
            continue;
        }
        out.insert(lower_name);
    }
}

fn walk_loose_dir(
    disk_dir: &Path,
    vfs_prefix: &str,
    norm_ext: Option<&str>,
    recursive: bool,
    depth: usize,
    out: &mut BTreeSet<String>,
) {
    if depth >= MAX_LOOSE_WALK_DEPTH {
        tracing::warn!(
            dir = %disk_dir.display(),
            max_depth = MAX_LOOSE_WALK_DEPTH,
            "skipping loose directory walk beyond maximum recursion depth"
        );
        return;
    }
    let entries = match fs::read_dir(disk_dir) {
        Ok(entries) => entries,
        Err(err) => {
            tracing::warn!(
                dir = %disk_dir.display(),
                error = %err,
                "skipping unreadable loose directory during VFS listing"
            );
            return;
        }
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let lower_name = name.to_ascii_lowercase();
        let vfs_path = if vfs_prefix.is_empty() {
            lower_name
        } else {
            format!("{vfs_prefix}/{lower_name}")
        };

        if file_type.is_dir() {
            if vfs_prefix.is_empty() && vfs_path == DLCACHE_DIR {
                continue;
            }
            if recursive {
                walk_loose_dir(&path, &vfs_path, norm_ext, true, depth + 1, out);
            }
        } else if file_type.is_file() {
            if vfs_prefix.is_empty()
                && (vfs_path.ends_with(".pk3") || vfs_path.ends_with(".pk3.tmp"))
            {
                continue;
            }
            if let Some(ext) = norm_ext
                && !vfs_path.ends_with(ext)
            {
                continue;
            }
            out.insert(vfs_path);
        }
    }
}
