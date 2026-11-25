//! VFS path normalization and strict download path sanitization.

use std::path::PathBuf;

use crate::error::VfsError;

/// Normalize a virtual filesystem file path to lowercase forward-slash form.
///
/// Enforces W:ET VFS path invariants:
/// - Rejects empty paths and null bytes (`\0`).
/// - Normalizes backslashes (`\`) to forward slashes (`/`).
/// - Strictly rejects leading slashes (`/`, `\`), trailing slashes, `..` traversal components,
///   and Windows drive prefixes (e.g. `C:...`).
/// - Collapses redundant internal `/` and `.` segments.
/// - Lowercases ASCII characters for case-insensitive lookups.
pub fn normalize_vfs_path(path: &str) -> Result<String, VfsError> {
    if path.is_empty() {
        return Err(VfsError::InvalidPath {
            path: path.to_owned(),
            reason: "path is empty",
        });
    }
    if path.as_bytes().contains(&0) {
        return Err(VfsError::InvalidPath {
            path: path.to_owned(),
            reason: "path contains null byte",
        });
    }

    let replaced = path.replace('\\', "/");

    if replaced.starts_with('/') {
        return Err(VfsError::InvalidPath {
            path: path.to_owned(),
            reason: "leading slash is not allowed",
        });
    }
    if replaced.ends_with('/') {
        return Err(VfsError::InvalidPath {
            path: path.to_owned(),
            reason: "trailing slash is not allowed for file paths",
        });
    }
    if has_drive_prefix(&replaced) {
        return Err(VfsError::InvalidPath {
            path: path.to_owned(),
            reason: "drive letter prefix is not allowed",
        });
    }

    let mut normalized = Vec::new();
    for segment in replaced.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err(VfsError::InvalidPath {
                path: path.to_owned(),
                reason: "parent directory traversal ('..') is not allowed",
            });
        }
        normalized.push(segment.to_ascii_lowercase());
    }

    if normalized.is_empty() {
        return Err(VfsError::InvalidPath {
            path: path.to_owned(),
            reason: "path resolves to empty",
        });
    }

    Ok(normalized.join("/"))
}

/// Normalize a virtual filesystem directory path for listing operations.
///
/// Unlike [`normalize_vfs_path`], an empty string `""` or `"."` is accepted and normalized to
/// `""` (meaning the VFS root), and a trailing slash such as `"maps/"` is permitted and stripped.
/// Leading slashes, null bytes, drive prefixes, and `..` components are still strictly rejected.
pub fn normalize_vfs_dir(dir: &str) -> Result<String, VfsError> {
    if dir.is_empty() {
        return Ok(String::new());
    }
    if dir.as_bytes().contains(&0) {
        return Err(VfsError::InvalidPath {
            path: dir.to_owned(),
            reason: "directory path contains null byte",
        });
    }

    let replaced = dir.replace('\\', "/");

    if replaced.starts_with('/') {
        return Err(VfsError::InvalidPath {
            path: dir.to_owned(),
            reason: "leading slash is not allowed",
        });
    }
    if has_drive_prefix(&replaced) {
        return Err(VfsError::InvalidPath {
            path: dir.to_owned(),
            reason: "drive letter prefix is not allowed",
        });
    }

    let mut normalized = Vec::new();
    for segment in replaced.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err(VfsError::InvalidPath {
                path: dir.to_owned(),
                reason: "parent directory traversal ('..') is not allowed",
            });
        }
        normalized.push(segment.to_ascii_lowercase());
    }

    Ok(normalized.join("/"))
}

/// Validate a game directory name (e.g. `fs_game` such as `"etmain"` or `"legacy"`).
pub(crate) fn validate_game_dir(game_dir: &str) -> Result<String, VfsError> {
    let trimmed = game_dir.trim();
    if trimmed.is_empty() {
        return Ok("etmain".to_owned());
    }
    if trimmed.as_bytes().contains(&0) {
        return Err(VfsError::InvalidPath {
            path: game_dir.to_owned(),
            reason: "fs_game contains null byte",
        });
    }
    if trimmed.contains('/') || trimmed.contains('\\') || trimmed == "." || trimmed == ".." {
        return Err(VfsError::InvalidPath {
            path: game_dir.to_owned(),
            reason: "fs_game must be a single directory name without separators or '..'",
        });
    }
    if has_drive_prefix(trimmed) {
        return Err(VfsError::InvalidPath {
            path: game_dir.to_owned(),
            reason: "fs_game must not contain a drive prefix",
        });
    }
    Ok(trimmed.to_owned())
}

/// Strictly sanitize a server-supplied autodownload relative path.
///
/// Only paths of the exact form `<mod>/<filename>.pk3` are accepted:
/// - Exact 2 forward-slash separated segments (no leading `/`, no trailing `/`, no nested subdirs,
///   no backslashes).
/// - Filename must end with lowercase `.pk3` and have a non-empty stem.
/// - Every character in both segments must be ASCII alphanumeric, `_`, `-`, or `.`.
/// - Neither segment may start with `.` or contain `..`.
/// - No null bytes, control characters, whitespace, or drive letters (`:`).
pub fn sanitize_download_path(rel_path: &str) -> Result<PathBuf, VfsError> {
    if rel_path.is_empty() {
        return Err(VfsError::UnsafeDownloadPath {
            path: rel_path.to_owned(),
            reason: "download path is empty",
        });
    }
    if rel_path.as_bytes().contains(&0) {
        return Err(VfsError::UnsafeDownloadPath {
            path: rel_path.to_owned(),
            reason: "download path contains null byte",
        });
    }
    if rel_path.contains('\\') {
        return Err(VfsError::UnsafeDownloadPath {
            path: rel_path.to_owned(),
            reason: "backslashes are not allowed in download paths",
        });
    }
    if rel_path.starts_with('/') || rel_path.ends_with('/') {
        return Err(VfsError::UnsafeDownloadPath {
            path: rel_path.to_owned(),
            reason: "leading or trailing slashes are not allowed",
        });
    }
    if has_drive_prefix(rel_path) {
        return Err(VfsError::UnsafeDownloadPath {
            path: rel_path.to_owned(),
            reason: "drive letter prefixes are not allowed",
        });
    }

    let mut parts = rel_path.split('/');
    let mod_dir = parts.next().unwrap_or("");
    let file_name = match parts.next() {
        Some(name) if parts.next().is_none() => name,
        _ => {
            return Err(VfsError::UnsafeDownloadPath {
                path: rel_path.to_owned(),
                reason: "download path must have exact '<mod>/<filename>.pk3' 2-segment form",
            });
        }
    };

    validate_download_segment(rel_path, mod_dir, "mod directory")?;
    validate_download_segment(rel_path, file_name, "filename")?;

    let Some(stem) = file_name.strip_suffix(".pk3") else {
        return Err(VfsError::UnsafeDownloadPath {
            path: rel_path.to_owned(),
            reason: "download filename must end with lowercase '.pk3'",
        });
    };

    if stem.is_empty() {
        return Err(VfsError::UnsafeDownloadPath {
            path: rel_path.to_owned(),
            reason: "download filename stem before '.pk3' is empty",
        });
    }

    Ok(PathBuf::from(mod_dir).join(file_name))
}

fn validate_download_segment(
    full_path: &str,
    segment: &str,
    label: &'static str,
) -> Result<(), VfsError> {
    if segment.is_empty() {
        return Err(VfsError::UnsafeDownloadPath {
            path: full_path.to_owned(),
            reason: if label == "mod directory" {
                "mod directory segment is empty"
            } else {
                "filename segment is empty"
            },
        });
    }
    if segment.starts_with('.') {
        return Err(VfsError::UnsafeDownloadPath {
            path: full_path.to_owned(),
            reason: "path segments must not start with '.'",
        });
    }
    if segment.contains("..") {
        return Err(VfsError::UnsafeDownloadPath {
            path: full_path.to_owned(),
            reason: "path segments must not contain '..'",
        });
    }
    if !segment
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return Err(VfsError::UnsafeDownloadPath {
            path: full_path.to_owned(),
            reason: "path contains disallowed characters (only ASCII alphanumeric, '_', '-', '.' allowed)",
        });
    }
    Ok(())
}

fn has_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}
