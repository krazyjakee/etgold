//! Case-insensitive loose-file lookup and directory walking.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use crate::error::VfsError;

use super::DirLayer;

/// Resolve a normalized lowercase VFS path inside a loose directory, falling back to
/// case-insensitive component matching on case-sensitive filesystems.
pub(super) fn resolve_loose_file(dir: &DirLayer, normalized_path: &str) -> Option<PathBuf> {
    let mut segments = normalized_path.split('/');
    let first_segment = segments.next()?;
    let Some(candidates) = dir.top_level_entries.get(first_segment) else {
        // `base_path` directories are read-only, while runtime loose writes in `home_path`
        // read back through VFS are `.cfg` scripts (`writeconfig`). Skip the `PathBuf`
        // allocation and `stat` syscall whenever the top-level entry did not exist at mount.
        if dir.tier.is_home_dir() && normalized_path.ends_with(".cfg") {
            let direct = dir.root.join(normalized_path);
            if direct.is_file() {
                return Some(direct);
            }
        }
        return None;
    };

    let direct = dir.root.join(normalized_path);
    if direct.is_file() {
        return Some(direct);
    }

    let rest_segments: Vec<&str> = segments.collect();

    for top_path in candidates {
        let mut current = top_path.clone();
        let mut matched = true;
        for (idx, segment) in rest_segments.iter().enumerate() {
            let is_last = idx + 1 == rest_segments.len();
            let exact = current.join(segment);
            if (is_last && exact.is_file()) || (!is_last && exact.is_dir()) {
                current = exact;
                continue;
            }
            if !current.is_dir() {
                matched = false;
                break;
            }
            let Ok(entries) = fs::read_dir(&current) else {
                matched = false;
                break;
            };
            let mut found = None;
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str()
                    && name.eq_ignore_ascii_case(segment)
                {
                    let p = entry.path();
                    if (is_last && p.is_file()) || (!is_last && p.is_dir()) {
                        found = Some(p);
                        break;
                    }
                }
            }
            if let Some(p) = found {
                current = p;
            } else {
                matched = false;
                break;
            }
        }
        if matched && current.is_file() {
            return Some(current);
        }
    }

    None
}

/// Resolve a normalized VFS directory inside a loose directory root (case-insensitively).
fn resolve_loose_dir(root: &Path, norm_dir: &str) -> Option<PathBuf> {
    if norm_dir.is_empty() {
        return root.is_dir().then(|| root.to_path_buf());
    }
    let direct = root.join(norm_dir);
    if direct.is_dir() {
        return Some(direct);
    }

    let mut current = root.to_path_buf();
    for segment in norm_dir.split('/') {
        let entries = fs::read_dir(&current).ok()?;
        let mut found = None;
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str()
                && name.eq_ignore_ascii_case(segment)
                && entry.path().is_dir()
            {
                found = Some(entry.path());
                break;
            }
        }
        current = found?;
    }

    current.is_dir().then_some(current)
}

/// Maximum directory nesting depth visited when listing loose files.
const MAX_LOOSE_WALK_DEPTH: usize = 32;

pub(super) fn collect_loose_dir_files(
    root: &Path,
    norm_dir: &str,
    norm_ext: Option<&str>,
    recursive: bool,
    out: &mut BTreeSet<String>,
) -> Result<(), VfsError> {
    let Some(start_dir) = resolve_loose_dir(root, norm_dir) else {
        return Ok(());
    };
    walk_loose_dir(&start_dir, norm_dir, norm_ext, recursive, 0, out)
}

pub(super) fn collect_loose_subdirs(
    root: &Path,
    norm_dir: &str,
    out: &mut BTreeSet<String>,
) -> Result<(), VfsError> {
    let Some(start_dir) = resolve_loose_dir(root, norm_dir) else {
        return Ok(());
    };
    for entry in fs::read_dir(&start_dir)? {
        let entry = entry?;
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
        if norm_dir.is_empty() && lower_name == crate::path::DLCACHE_DIR {
            continue;
        }
        out.insert(lower_name);
    }
    Ok(())
}

fn walk_loose_dir(
    disk_dir: &Path,
    vfs_prefix: &str,
    norm_ext: Option<&str>,
    recursive: bool,
    depth: usize,
    out: &mut BTreeSet<String>,
) -> Result<(), VfsError> {
    if depth >= MAX_LOOSE_WALK_DEPTH {
        tracing::warn!(
            dir = %disk_dir.display(),
            max_depth = MAX_LOOSE_WALK_DEPTH,
            "skipping loose directory walk beyond maximum recursion depth"
        );
        return Ok(());
    }
    for entry in fs::read_dir(disk_dir)? {
        let entry = entry?;
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
            continue;
        };
        let lower_name = name.to_ascii_lowercase();
        let vfs_path = if vfs_prefix.is_empty() {
            lower_name
        } else {
            format!("{vfs_prefix}/{lower_name}")
        };

        if file_type.is_dir() {
            if recursive {
                walk_loose_dir(&path, &vfs_path, norm_ext, true, depth + 1, out)?;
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
    Ok(())
}
