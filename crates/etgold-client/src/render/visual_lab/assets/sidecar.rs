//! Local cosmetic-only PBR sidecar loader: loose files under `<homepath>/etgold_pbr/` and
//! optional cosmetic `.pk3` packs, strictly outside the `sv_pure` VFS.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use etgold_shader::normalize_shader_name;
use image::RgbaImage;
use zip::ZipArchive;

/// Maximum raw file size (bytes) read from `<homepath>/etgold_pbr/` for a single cosmetic
/// sidecar texture before decoding.
pub(crate) const MAX_SIDECAR_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Allowed cosmetic-only PBR sidecar suffixes. Never includes diffuse or alpha
/// overrides. `_orm` packs `R = AO`, `G = Roughness`, `B = Metallic`.
pub const ALLOWED_PBR_SIDECAR_SUFFIXES: [&str; 6] = ["_n", "_r", "_m", "_h", "_ao", "_orm"];

/// Subdirectory under `fs_homepath` scanned for user-installed cosmetic PBR sidecar packs.
pub const PBR_SIDECAR_SUBDIR: &str = "etgold_pbr";

/// Supported cosmetic PBR sidecar image extensions in precedence order.
pub(crate) const SIDECAR_IMAGE_EXTS: [&str; 5] = ["png", "tga", "webp", "jpg", "dds"];

/// Normalized sidecar base path, rejecting empty, absolute, drive-qualified and `..` traversal
/// paths.
pub(crate) fn safe_sidecar_base(texture_path: &str) -> Option<String> {
    let base = normalize_shader_name(texture_path);
    let unsafe_path =
        base.is_empty() || base.starts_with('/') || base.contains("..") || base.contains(':');
    (!unsafe_path).then_some(base)
}

/// Resolves an optional user-installed cosmetic PBR sidecar texture (`_n`, `_r`, `_m`, `_h`,
/// `_ao`, `_orm`) from `<homepath>/etgold_pbr/` outside the `sv_pure 1` VFS `.pk3` manifest.
///
/// Rejects any non-cosmetic suffix, absolute paths, or `..` traversal components.
#[must_use]
pub fn resolve_cosmetic_sidecar_image(
    sidecar_root: &Path,
    texture_path: &str,
    suffix: &str,
) -> Option<RgbaImage> {
    if !ALLOWED_PBR_SIDECAR_SUFFIXES.contains(&suffix) {
        return None;
    }
    let normalized = safe_sidecar_base(texture_path)?;
    for ext in SIDECAR_IMAGE_EXTS {
        let rel = format!("{normalized}{suffix}.{ext}");
        let full = sidecar_root.join(&rel);
        let Ok(meta) = std::fs::metadata(&full) else {
            continue;
        };
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_SIDECAR_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&full) else {
            continue;
        };
        // Enforce explicit dimension (<= 4096x4096), allocation (<= 64 MiB), and non-zero
        // image bounds on untrusted cosmetic sidecars.
        if let Some(img) = crate::ui::vfs_assets::decode_rgba(&bytes, &rel) {
            return Some(img);
        }
    }
    None
}

#[derive(Debug, Clone)]
struct SidecarPakEntry {
    archive_idx: usize,
    entry_idx: usize,
    ext_rank: usize,
    raw_name: String,
}

/// Parses a ZIP entry path inside a cosmetic PBR `.pk3`, returning
/// `(normalized_base_texture, allowed_suffix, ext_rank)` only when the entry is a safe,
/// cosmetic-only PBR sidecar (`_n`, `_r`, `_m`, `_h`, `_ao`, `_orm`).
fn parse_cosmetic_pak_entry(raw_name: &str) -> Option<(String, &'static str, usize)> {
    let cleaned = raw_name.trim().replace('\\', "/");
    let cleaned = cleaned.trim_start_matches('/');
    if cleaned.is_empty()
        || cleaned.ends_with('/')
        || cleaned.contains("..")
        || cleaned.contains(':')
    {
        return None;
    }
    let (stem, ext) = cleaned.rsplit_once('.')?;
    let ext_rank = SIDECAR_IMAGE_EXTS
        .iter()
        .position(|candidate| candidate.eq_ignore_ascii_case(ext))?;
    let stem_lower = stem.to_ascii_lowercase();
    let (base_raw, matched_suffix) = ALLOWED_PBR_SIDECAR_SUFFIXES
        .iter()
        .find_map(|&sfx| stem_lower.strip_suffix(sfx).map(|base| (base, sfx)))?;
    Some((safe_sidecar_base(base_raw)?, matched_suffix, ext_rank))
}

fn pak_paths_signature(paths: &[PathBuf]) -> Vec<(PathBuf, u64)> {
    paths
        .iter()
        .filter_map(|p| {
            let meta = std::fs::metadata(p).ok()?;
            meta.is_file().then(|| (p.clone(), meta.len()))
        })
        .collect()
}

fn discover_paks_from_sidecar_root(sidecar_root: &Path) -> Vec<PathBuf> {
    if sidecar_root.file_name() != Some(OsStr::new(PBR_SIDECAR_SUBDIR)) {
        return Vec::new();
    }
    let Some(home) = sidecar_root.parent() else {
        return Vec::new();
    };
    crate::ui::hd_textures::cosmetic_pbr_pack_paks(home)
}

/// Read-only, thread-safe index of cosmetic-only PBR sidecars (`_n`, `_r`, `_m`, `_h`, `_ao`,
/// `_orm`) packaged in optional `.pk3` archives under
/// `<homepath>/etgold-packs/{etgold-pbr,etgold-hd}/installed/`.
///
/// Strictly decoupled from `etgold_vfs::Vfs` so `sv_pure 1` server checksums and pure manifests
/// are never altered. Diffuse textures, shaders, scripts, and traversal paths are ignored at index
/// time and cannot be read through this index.
pub struct CosmeticSidecarPacks {
    archives: Vec<Mutex<ZipArchive<BufReader<File>>>>,
    entries: HashMap<(String, &'static str), SidecarPakEntry>,
}

impl std::fmt::Debug for CosmeticSidecarPacks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CosmeticSidecarPacks")
            .field("archives", &self.archives.len())
            .field("entries", &self.entries.len())
            .finish()
    }
}

impl CosmeticSidecarPacks {
    /// Returns the lightweight `(path, byte_len)` signature of cosmetic `.pk3` packs discoverable
    /// from `sidecar_root` (when `sidecar_root` is `<homepath>/etgold_pbr`), for cache reuse.
    #[must_use]
    pub fn discover_signature_from_sidecar_root(sidecar_root: &Path) -> Vec<(PathBuf, u64)> {
        let paks = discover_paks_from_sidecar_root(sidecar_root);
        pak_paths_signature(&paks)
    }

    /// Indexes cosmetic PBR `.pk3` packs discovered from `<homepath>/etgold-packs/` given
    /// `sidecar_root = <homepath>/etgold_pbr`. Returns `None` when no `.pk3` contains PBR sidecars.
    #[must_use]
    pub fn from_sidecar_root(sidecar_root: &Path) -> Option<Arc<Self>> {
        let paks = discover_paks_from_sidecar_root(sidecar_root);
        Self::from_pak_paths(&paks)
    }

    /// Indexes cosmetic PBR sidecar entries from `paths` in precedence order (earlier archives win;
    /// within the same archive, `png` > `tga` > `jpg` > `dds`).
    #[must_use]
    fn from_pak_paths(paths: &[PathBuf]) -> Option<Arc<Self>> {
        if paths.is_empty() {
            return None;
        }
        let mut archives: Vec<Mutex<ZipArchive<BufReader<File>>>> = Vec::new();
        let mut entries: HashMap<(String, &'static str), SidecarPakEntry> = HashMap::new();

        for path in paths {
            let Ok(file) = File::open(path) else {
                continue;
            };
            let archive = match ZipArchive::new(BufReader::new(file)) {
                Ok(a) => a,
                Err(err) => {
                    tracing::warn!(
                        archive = %path.display(),
                        %err,
                        "skipping unreadable cosmetic PBR sidecar .pk3"
                    );
                    continue;
                }
            };
            if archive.len() > etgold_vfs::MAX_PK3_ENTRIES {
                tracing::warn!(
                    archive = %path.display(),
                    entries = archive.len(),
                    limit = etgold_vfs::MAX_PK3_ENTRIES,
                    "skipping oversized cosmetic PBR sidecar .pk3"
                );
                continue;
            }
            let archive_idx = archives.len();
            let mut added_any = false;
            for entry_idx in 0..archive.len() {
                let Ok(meta) = archive.by_index_data(entry_idx) else {
                    continue;
                };
                if meta.is_dir()
                    || meta.is_symlink()
                    || meta.size() == 0
                    || meta.size() > MAX_SIDECAR_FILE_BYTES
                {
                    continue;
                }
                let Ok(raw_name) = meta.name() else {
                    continue;
                };
                let Some((base, suffix, ext_rank)) = parse_cosmetic_pak_entry(&raw_name) else {
                    continue;
                };
                let candidate = SidecarPakEntry {
                    archive_idx,
                    entry_idx,
                    ext_rank,
                    raw_name: raw_name.to_string(),
                };
                match entries.entry((base, suffix)) {
                    Entry::Vacant(slot) => {
                        slot.insert(candidate);
                        added_any = true;
                    }
                    // Earlier archives take precedence; within the same archive, prefer
                    // higher-priority extensions (`png` > `tga` > `jpg` > `dds`).
                    Entry::Occupied(mut slot)
                        if slot.get().archive_idx == archive_idx
                            && ext_rank < slot.get().ext_rank =>
                    {
                        slot.insert(candidate);
                    }
                    Entry::Occupied(_) => {}
                }
            }
            if added_any {
                archives.push(Mutex::new(archive));
            }
        }

        if entries.is_empty() {
            return None;
        }
        Some(Arc::new(Self { archives, entries }))
    }

    #[cfg(test)]
    pub(super) fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Resolves and decodes a cosmetic PBR sidecar image from the indexed `.pk3` packs.
    #[must_use]
    pub fn resolve(&self, texture_path: &str, suffix: &str) -> Option<RgbaImage> {
        let matched_suffix = *ALLOWED_PBR_SIDECAR_SUFFIXES
            .iter()
            .find(|&&allowed| allowed == suffix)?;
        let normalized = safe_sidecar_base(texture_path)?;
        let entry = self.entries.get(&(normalized, matched_suffix))?;
        let bytes = {
            let mut archive = self.archives.get(entry.archive_idx)?.lock().ok()?;
            let mut file = archive.by_index(entry.entry_idx).ok()?;
            let declared = file.size();
            if declared == 0 || declared > MAX_SIDECAR_FILE_BYTES {
                return None;
            }
            let mut buf = Vec::with_capacity(declared.min(1024 * 1024) as usize);
            (&mut file)
                .take(MAX_SIDECAR_FILE_BYTES + 1)
                .read_to_end(&mut buf)
                .ok()?;
            if buf.is_empty() || buf.len() as u64 > MAX_SIDECAR_FILE_BYTES {
                return None;
            }
            buf
        };
        crate::ui::vfs_assets::decode_rgba(&bytes, &entry.raw_name)
    }
}

/// Resolves a cosmetic PBR sidecar (`_n`, `_r`, `_m`, `_h`, `_ao`, `_orm`), giving loose files
/// under `sidecar_root` precedence over optional cosmetic `.pk3` `packs`.
#[must_use]
pub fn resolve_cosmetic_sidecar_with_packs(
    sidecar_root: Option<&Path>,
    packs: Option<&CosmeticSidecarPacks>,
    texture_path: &str,
    suffix: &str,
) -> Option<RgbaImage> {
    if let Some(root) = sidecar_root
        && let Some(img) = resolve_cosmetic_sidecar_image(root, texture_path, suffix)
    {
        return Some(img);
    }
    packs.and_then(|p| p.resolve(texture_path, suffix))
}
