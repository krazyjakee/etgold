//! VFS path normalization and strict download path sanitization.

use std::borrow::Cow;
use std::path::PathBuf;

use crate::error::VfsError;

/// Maximum length of a single game directory name (`fs_game` / `fs_basegame`).
const MAX_GAME_DIR_LEN: usize = 64;

/// Maximum length of a single download path segment (`<mod>` or `<file>.pk3`).
const MAX_DOWNLOAD_SEGMENT_LEN: usize = 128;

/// Maximum length of a sanitized map stem (e.g. `"oasis"`, `"sw_goldrush_te"`).
const MAX_MAP_STEM_LEN: usize = 64;

/// Returns `true` if `segment` (ignoring any `.ext` suffix) matches a Windows DOS reserved
/// device name (`CON`, `PRN`, `AUX`, `NUL`, `CONIN$`, `CONOUT$`, `COM0..9`, `LPT0..9`). A
/// server-chosen download name like `COM1.pk3` would otherwise stream bytes to a serial port.
pub(crate) fn is_windows_reserved_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment);
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "CONIN$"
            | "CONOUT$"
            | "COM0"
            | "LPT0"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Returns `true` if `name` collides with an ETGold internal `fs_homepath` directory that must
/// never be mounted or targeted as a server/mod `fs_game`.
fn is_reserved_home_dir(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "dlcache" | "etgold-packs" | "etgold-cache" | "cache" | "screenshots" | "videos" | "crash"
    )
}

/// Normalize a virtual filesystem file path to lowercase forward-slash form, borrowing the
/// input without allocating when it is already canonical.
///
/// Enforces W:ET VFS path invariants:
/// - Rejects empty paths, null bytes (`\0`), and ASCII control characters (`\r`, `\n`, etc.).
/// - Normalizes backslashes (`\`) to forward slashes (`/`).
/// - Strictly rejects leading slashes (`/`, `\`), trailing slashes, `..` traversal components,
///   Windows drive prefixes (`C:...`), and colons (`:`, blocking NTFS Alternate Data Streams).
/// - Collapses redundant internal `/` and `.` segments.
/// - Lowercases ASCII characters for case-insensitive lookups.
pub fn normalize_vfs_path_cow(path: &str) -> Result<Cow<'_, str>, VfsError> {
    let bytes = path.as_bytes();
    if bytes.is_empty() {
        return Err(VfsError::InvalidPath {
            path: path.to_owned(),
            reason: "path is empty",
        });
    }
    // A pk3 entry named `demos/x\nseta …\n.dm_84` would otherwise smuggle a newline into console
    // command lines (`demo "<name>"`) that UI code builds from VFS listings.
    if bytes.iter().any(|&b| b < 0x20 || b == 0x7F) {
        return Err(VfsError::InvalidPath {
            path: path.to_owned(),
            reason: "path contains control character",
        });
    }
    if matches!(bytes[0], b'/' | b'\\') {
        return Err(VfsError::InvalidPath {
            path: path.to_owned(),
            reason: "leading slash is not allowed",
        });
    }
    if matches!(bytes[bytes.len() - 1], b'/' | b'\\') {
        return Err(VfsError::InvalidPath {
            path: path.to_owned(),
            reason: "trailing slash is not allowed for file paths",
        });
    }
    if has_drive_prefix(path) || bytes.contains(&b':') {
        return Err(VfsError::InvalidPath {
            path: path.to_owned(),
            reason: "drive letter or colon is not allowed",
        });
    }

    // Fast path: check in one pass whether `path` is already canonical (forward slashes only,
    // no uppercase ASCII, no empty `//` segments, no `.` or `..` segments).
    let mut needs_alloc = false;
    let mut seg_start = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'/' {
            let seg = &bytes[seg_start..i];
            if seg.is_empty() || seg == b"." {
                needs_alloc = true;
                break;
            }
            if seg == b".." {
                return Err(VfsError::InvalidPath {
                    path: path.to_owned(),
                    reason: "parent directory traversal ('..') is not allowed",
                });
            }
            seg_start = i + 1;
        } else if b == b'\\' || b.is_ascii_uppercase() {
            needs_alloc = true;
            break;
        }
    }
    if !needs_alloc {
        let last_seg = &bytes[seg_start..];
        if last_seg == b".." {
            return Err(VfsError::InvalidPath {
                path: path.to_owned(),
                reason: "parent directory traversal ('..') is not allowed",
            });
        }
        if last_seg != b"." {
            return Ok(Cow::Borrowed(path));
        }
    }

    let mut out = String::with_capacity(path.len());
    normalize_vfs_segments(path, &mut out)?;

    if out.is_empty() {
        return Err(VfsError::InvalidPath {
            path: path.to_owned(),
            reason: "path resolves to empty",
        });
    }

    out.make_ascii_lowercase();
    Ok(Cow::Owned(out))
}

/// Normalize a virtual filesystem file path to lowercase forward-slash form.
///
/// See [`normalize_vfs_path_cow`] for the enforced W:ET VFS path invariants and zero-allocation
/// borrowing variant.
pub fn normalize_vfs_path(path: &str) -> Result<String, VfsError> {
    normalize_vfs_path_cow(path).map(Cow::into_owned)
}

/// Normalize a virtual filesystem directory path for listing operations.
///
/// Unlike [`normalize_vfs_path`], an empty string `""` or `"."` is accepted and normalized to
/// `""` (meaning the VFS root), and a trailing slash such as `"maps/"` is permitted and stripped.
/// Leading slashes, null bytes, drive prefixes, and `..` components are still strictly rejected.
pub fn normalize_vfs_dir(dir: &str) -> Result<String, VfsError> {
    let bytes = dir.as_bytes();
    if bytes.is_empty() {
        return Ok(String::new());
    }
    if bytes.iter().any(|&b| b < 0x20 || b == 0x7F) {
        return Err(VfsError::InvalidPath {
            path: dir.to_owned(),
            reason: "directory path contains control character",
        });
    }
    if matches!(bytes[0], b'/' | b'\\') {
        return Err(VfsError::InvalidPath {
            path: dir.to_owned(),
            reason: "leading slash is not allowed",
        });
    }
    if has_drive_prefix(dir) || bytes.contains(&b':') {
        return Err(VfsError::InvalidPath {
            path: dir.to_owned(),
            reason: "drive letter or colon is not allowed",
        });
    }

    let mut out = String::with_capacity(dir.len());
    normalize_vfs_segments(dir, &mut out)?;
    out.make_ascii_lowercase();
    Ok(out)
}

fn normalize_vfs_segments(input: &str, out: &mut String) -> Result<(), VfsError> {
    for segment in input.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            return Err(VfsError::InvalidPath {
                path: input.to_owned(),
                reason: "parent directory traversal ('..') is not allowed",
            });
        }
        if !out.is_empty() {
            out.push('/');
        }
        out.push_str(segment);
    }
    Ok(())
}

/// Validate a game directory name (e.g. `fs_game` such as `"etmain"` or `"legacy"`).
pub(crate) fn validate_game_dir(game_dir: &str) -> Result<String, VfsError> {
    let trimmed = game_dir.trim();
    if trimmed.is_empty() {
        return Ok("etmain".to_owned());
    }
    if trimmed.len() > MAX_GAME_DIR_LEN {
        return Err(VfsError::InvalidPath {
            path: game_dir.to_owned(),
            reason: "fs_game exceeds maximum length",
        });
    }
    if trimmed.starts_with('.') || trimmed.ends_with('.') || trimmed.contains("..") {
        return Err(VfsError::InvalidPath {
            path: game_dir.to_owned(),
            reason: "fs_game must not start/end with '.' or contain '..'",
        });
    }
    if trimmed.contains(['/', '\\', ':', '<', '>', '"', '|', '?', '*'])
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(VfsError::InvalidPath {
            path: game_dir.to_owned(),
            reason: "fs_game contains disallowed path characters",
        });
    }
    if is_windows_reserved_name(trimmed) || is_reserved_home_dir(trimmed) {
        return Err(VfsError::InvalidPath {
            path: game_dir.to_owned(),
            reason: "fs_game uses a reserved directory name",
        });
    }
    Ok(trimmed.to_owned())
}

/// Subdirectory under `<fs_homepath>/<mod>/` where server autodownloaded `.pk3` files are
/// quarantined (matching ET:Legacy 2.77+'s `dlcache` download container system).
pub const DLCACHE_DIR: &str = "dlcache";

/// Strictly sanitize a server-supplied autodownload relative path.
///
/// Only paths of the exact form `<mod>/<filename>.pk3` are accepted:
/// - Exact 2 forward-slash separated segments (no leading `/`, no trailing `/`, no nested subdirs,
///   no backslashes).
/// - Filename must end with `.pk3` (any case, e.g. `.PK3`) and have a non-empty stem.
/// - Every character in both segments must pass [`is_valid_download_segment`]: ASCII
///   alphanumeric or one of the punctuation characters common in community pak names
///   (`_ - . ~ + ! ( ) @ # $ % ^ = ,`).
/// - Neither segment may start with `.` or contain `..`.
/// - No null bytes, control characters, whitespace, drive letters (`:`) or Windows-forbidden
///   characters (`< > " | ? *`).
pub fn sanitize_download_path(rel_path: &str) -> Result<PathBuf, VfsError> {
    sanitize_download_path_inner(rel_path, false)
}

/// Sanitize a local autodownload destination path under `fs_homepath`.
///
/// Accepts the same strict 2-segment `<mod>/<filename>.pk3` form as [`sanitize_download_path`],
/// plus the quarantined 3-segment `<mod>/dlcache/<filename>.pk3` form used for server
/// autodownloads. Any other subdirectory is rejected.
pub fn sanitize_local_download_path(rel_path: &str) -> Result<PathBuf, VfsError> {
    sanitize_download_path_inner(rel_path, true)
}

fn sanitize_download_path_inner(rel_path: &str, allow_dlcache: bool) -> Result<PathBuf, VfsError> {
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
    let second = parts.next();
    let third = parts.next();
    let (in_dlcache, file_name) = match (second, third, parts.next()) {
        (Some(name), None, None) => (false, name),
        (Some(DLCACHE_DIR), Some(name), None) if allow_dlcache => (true, name),
        _ => {
            return Err(VfsError::UnsafeDownloadPath {
                path: rel_path.to_owned(),
                reason: if allow_dlcache {
                    "local download path must have '<mod>/<filename>.pk3' or \
                     '<mod>/dlcache/<filename>.pk3' form"
                } else {
                    "download path must have exact '<mod>/<filename>.pk3' 2-segment form"
                },
            });
        }
    };

    validate_download_segment(rel_path, mod_dir, "mod directory")?;
    validate_download_segment(rel_path, file_name, "filename")?;

    let Some(stem) = strip_pk3_extension(file_name) else {
        return Err(VfsError::UnsafeDownloadPath {
            path: rel_path.to_owned(),
            reason: "download filename must end with '.pk3'",
        });
    };

    if stem.is_empty() {
        return Err(VfsError::UnsafeDownloadPath {
            path: rel_path.to_owned(),
            reason: "download filename stem before '.pk3' is empty",
        });
    }

    let mut out = PathBuf::from(mod_dir);
    if in_dlcache {
        out.push(DLCACHE_DIR);
    }
    out.push(file_name);
    Ok(out)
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
    if segment.len() > MAX_DOWNLOAD_SEGMENT_LEN {
        return Err(VfsError::UnsafeDownloadPath {
            path: full_path.to_owned(),
            reason: "path segment exceeds maximum length",
        });
    }
    if segment.starts_with('.') || segment.ends_with('.') {
        return Err(VfsError::UnsafeDownloadPath {
            path: full_path.to_owned(),
            reason: "path segments must not start or end with '.'",
        });
    }
    if segment.contains("..") {
        return Err(VfsError::UnsafeDownloadPath {
            path: full_path.to_owned(),
            reason: "path segments must not contain '..'",
        });
    }
    if is_windows_reserved_name(segment) {
        return Err(VfsError::UnsafeDownloadPath {
            path: full_path.to_owned(),
            reason: "path segment uses a reserved Windows device name",
        });
    }
    if label == "mod directory" && is_reserved_home_dir(segment) {
        return Err(VfsError::UnsafeDownloadPath {
            path: full_path.to_owned(),
            reason: "mod directory uses a reserved ETGold directory name",
        });
    }
    if !segment.bytes().all(is_download_name_byte) {
        return Err(VfsError::UnsafeDownloadPath {
            path: full_path.to_owned(),
            reason: "path contains disallowed characters (only ASCII alphanumeric and \
                     '_ - . ~ + ! ( ) @ # $ % ^ = ,' allowed)",
        });
    }
    Ok(())
}

/// Whether `b` may appear in a download path segment: ASCII alphanumeric or punctuation that
/// community `.pk3` names use (`~` sorts after `z` to override `zzz*.pk3`). Separators (`/`,
/// `\`), drive colons, whitespace, control bytes and Windows-forbidden characters are refused.
fn is_download_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'_' | b'-'
                | b'.'
                | b'~'
                | b'+'
                | b'!'
                | b'('
                | b')'
                | b'@'
                | b'#'
                | b'$'
                | b'%'
                | b'^'
                | b'='
                | b','
        )
}

/// Whether `segment` is a safe single download path segment (a mod folder or a pak name with or
/// without its `.pk3` extension): non-empty, not starting with `.`, no `..`, and every byte
/// allowed by [`sanitize_download_path`]. `FS_CheckDirTraversal` only refuses `../`; this is the
/// stricter cross-platform form of it.
#[must_use]
pub fn is_valid_download_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment.len() <= MAX_DOWNLOAD_SEGMENT_LEN
        && !segment.starts_with('.')
        && !segment.ends_with('.')
        && !segment.contains("..")
        && !is_windows_reserved_name(segment)
        && segment.bytes().all(is_download_name_byte)
}

/// Validate and normalize a map name or path to its bare lowercase stem.
///
/// Strips a leading `maps/` prefix (case-insensitively, after normalizing `\` to `/`) and a
/// trailing `.bsp` or `.egw` suffix (case-insensitively). Rejects empty stems, stems longer than
/// 64 bytes, leading `.`, `..`, path separators, whitespace, quotes, or any character outside
/// `[A-Za-z0-9_.-]`.
#[must_use]
pub fn sanitize_map_stem(raw: &str) -> Option<String> {
    let normalized = raw.trim().replace('\\', "/").to_ascii_lowercase();
    let stripped = normalized.strip_prefix("maps/").unwrap_or(&normalized);
    let stem = stripped
        .strip_suffix(".bsp")
        .or_else(|| stripped.strip_suffix(".egw"))
        .unwrap_or(stripped);
    if stem.is_empty()
        || stem.len() > MAX_MAP_STEM_LEN
        || stem.starts_with('.')
        || stem.contains("..")
        || !stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    {
        return None;
    }
    Some(stem.to_owned())
}

/// `file_name` without a case-insensitive `.pk3` suffix, if it has one.
fn strip_pk3_extension(file_name: &str) -> Option<&str> {
    let split = file_name.len().checked_sub(4)?;
    let (stem, ext) = (file_name.get(..split)?, file_name.get(split..)?);
    ext.eq_ignore_ascii_case(".pk3").then_some(stem)
}

fn has_drive_prefix(s: &str) -> bool {
    let bytes = s.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_vfs_path_cow_borrows_canonical_paths() {
        for canonical in [
            "autoexec.cfg",
            "maps/oasis.bsp",
            "textures/common/caulk.tga",
            "a/.hidden/..file",
        ] {
            let res = normalize_vfs_path_cow(canonical).unwrap();
            assert!(
                matches!(res, Cow::Borrowed(s) if s == canonical),
                "expected Cow::Borrowed for {canonical:?}, got {res:?}"
            );
        }
    }

    #[test]
    fn normalize_vfs_path_cow_normalizes_and_rejects_invalid() {
        for (input, expected) in [
            ("Maps\\Oasis.BSP", "maps/oasis.bsp"),
            ("scripts//common.shader", "scripts/common.shader"),
            ("./textures/Egypt/Wall.TGA", "textures/egypt/wall.tga"),
            ("maps/.", "maps"),
        ] {
            let res = normalize_vfs_path_cow(input).unwrap();
            assert!(
                matches!(res, Cow::Owned(ref s) if s == expected),
                "expected Cow::Owned({expected:?}) for {input:?}, got {res:?}"
            );
        }

        for invalid in [
            "",
            ".",
            "..",
            "maps/..",
            "maps/../secret.txt",
            "maps/./..",
            "/maps/oasis.bsp",
            "maps/oasis.bsp/",
            "C:/foo.txt",
            "maps/a\0b.bsp",
        ] {
            assert!(
                normalize_vfs_path_cow(invalid).is_err(),
                "expected Err for {invalid:?}"
            );
        }
    }

    #[test]
    fn hostile_names_are_rejected() {
        for bad in ["demos/x\nseta foo 1\n.dm_84", "a\tb.cfg", "x\u{7f}.tga"] {
            assert!(normalize_vfs_path(bad).is_err(), "{bad:?}");
        }
        for bad in [
            "etmain/dlcache/COM1.pk3",
            "etmain/dlcache/nul.pk3",
            "etmain/dlcache/LPT9.foo.pk3",
            "etmain/dlcache/CONOUT$.pk3",
            "etmain./x.pk3",
        ] {
            assert!(sanitize_local_download_path(bad).is_err(), "{bad}");
        }
        for good in ["etmain/dlcache/com10.pk3", "etmain/dlcache/console.pk3"] {
            assert!(sanitize_local_download_path(good).is_ok(), "{good}");
        }
    }

    #[test]
    fn sanitize_map_stem_normalizes_and_rejects_unsafe_names() {
        assert_eq!(sanitize_map_stem("oasis").as_deref(), Some("oasis"));
        assert_eq!(
            sanitize_map_stem("  Maps\\GoldRush.BSP ").as_deref(),
            Some("goldrush")
        );
        assert_eq!(
            sanitize_map_stem("MAPS/ironvalley.EGW").as_deref(),
            Some("ironvalley")
        );
        assert_eq!(
            sanitize_map_stem("sw_goldrush_te-v1.2").as_deref(),
            Some("sw_goldrush_te-v1.2")
        );

        for bad in [
            "",
            "   ",
            ".bsp",
            ".egw",
            "maps/.bsp",
            ".hidden",
            "maps/.hidden.bsp",
            "..",
            "../oasis",
            "maps/../oasis.bsp",
            "a..b",
            "sub/oasis",
            "maps/sub/oasis.bsp",
            "oasis; quit",
            "oasis\"evil",
            "oasis\nquit",
            &"a".repeat(65),
        ] {
            assert_eq!(sanitize_map_stem(bad), None, "expected None for {bad:?}");
        }
    }
}
