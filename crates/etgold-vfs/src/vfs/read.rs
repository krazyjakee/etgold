//! File reads and existence checks across the active layers.

use std::borrow::Cow;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::Ordering;

use super::loose::resolve_loose_file;
use super::pk3::{Pk3Layer, read_pk3_entry};
use super::{LayerIndex, Vfs};
use crate::error::VfsError;
use crate::path::normalize_vfs_path_cow;

impl Vfs {
    /// Loose `.cfg` file for `normalized` while `sv_pure 1` is active (`FS_FOpenFileReadDir`
    /// lets config files come from the directory tree on pure servers, after the pure paks
    /// `FS_ReorderPurePaks` moved to the front). Directory layers keep their usual precedence:
    /// `fs_homepath/<fs_game>`, `fs_basepath/<fs_game>`, then the `etmain` folders.
    fn pure_exempt_loose_file(&self, normalized: &str) -> Option<PathBuf> {
        if !normalized.ends_with(".cfg") {
            return None;
        }
        self.dir_layers
            .iter()
            .find_map(|dir| resolve_loose_file(dir, normalized))
    }

    /// Read a file's raw bytes from the highest-precedence active layer.
    ///
    /// When `sv_pure 1` is active, non-pure `.pk3` archives (except client-managed texture
    /// packs) and loose files other than `.cfg` configs are ignored; if the file exists only
    /// outside the pure pak list,
    /// [`VfsError::PureViolation`] is returned.
    /// Reading an asset from a `.pk3` records that archive in `referenced_paks`; script, config,
    /// text and levelshot reads do not (ET `FS_FOpenFileReadDir` blacklist).
    pub fn read_bytes(&self, path: &str) -> Result<Vec<u8>, VfsError> {
        let normalized = normalize_vfs_path_cow(path)?;
        let key: &str = &normalized;

        if self.is_pure {
            if let Some(&(idx, zip_index)) = self.pure_pk3_index.get(key) {
                let pk3 = &self.pk3_layers[idx];
                let bytes = read_pk3_entry(pk3, zip_index)?;
                self.record_pk3_referenced(pk3, key);
                return Ok(bytes);
            }

            if let Some(disk_path) = self.pure_exempt_loose_file(key) {
                return Ok(fs::read(disk_path)?);
            }

            if self.exists_in_any_unfiltered_layer(key) {
                return Err(VfsError::PureViolation(normalized.into_owned()));
            }
            return Err(VfsError::NotFound(normalized.into_owned()));
        }

        let pk3_hit = self.pk3_index.get(key).copied();
        for dir in &self.dir_layers {
            if let Some((pk3_idx, _)) = pk3_hit
                && dir.tier > self.pk3_layers[pk3_idx].tier
            {
                break;
            }
            if let Some(disk_path) = resolve_loose_file(dir, key) {
                return Ok(fs::read(disk_path)?);
            }
        }
        if let Some((pk3_idx, zip_index)) = pk3_hit {
            let pk3 = &self.pk3_layers[pk3_idx];
            let bytes = read_pk3_entry(pk3, zip_index)?;
            self.record_pk3_referenced(pk3, key);
            return Ok(bytes);
        }

        Err(VfsError::NotFound(normalized.into_owned()))
    }

    /// Reads the highest-precedence match among `candidates` (e.g. a texture stem with multiple
    /// image extensions).
    ///
    /// Evaluates layers in W:ET precedence order first (so a higher-priority pak such as an HD
    /// texture pack or mod shipping `.jpg` overrides a lower-priority pak's `.tga`), breaking ties
    /// within the same layer by `candidates` order. Respects `sv_pure 1` and `sv_paks` ordering.
    pub fn read_first_by_layer_precedence<'a, S: AsRef<str>>(
        &self,
        candidates: &'a [S],
    ) -> Result<(&'a str, Vec<u8>), VfsError> {
        let normalized = normalize_candidates(candidates)?;

        if self.is_pure {
            for &pk3_idx in &self.pure_pk3_indices {
                let pk3 = &self.pk3_layers[pk3_idx];
                for &(orig_idx, ref key) in &normalized {
                    if let Some(&zip_index) = pk3.entries.get(key.as_ref()) {
                        let bytes = read_pk3_entry(pk3, zip_index)?;
                        self.record_pk3_referenced(pk3, key.as_ref());
                        return Ok((candidates[orig_idx].as_ref(), bytes));
                    }
                }
            }
            for &(orig_idx, ref key) in &normalized {
                if let Some(disk_path) = self.pure_exempt_loose_file(key.as_ref()) {
                    return Ok((candidates[orig_idx].as_ref(), fs::read(disk_path)?));
                }
            }
            if let Some((_, key)) = normalized
                .iter()
                .find(|(_, key)| self.exists_in_any_unfiltered_layer(key.as_ref()))
            {
                return Err(VfsError::PureViolation(key.as_ref().to_owned()));
            }
            return Err(VfsError::NotFound(normalized[0].1.as_ref().to_owned()));
        }

        for &layer in &self.ordered_layers {
            match layer {
                LayerIndex::Dir(idx) => {
                    let dir = &self.dir_layers[idx];
                    for &(orig_idx, ref key) in &normalized {
                        if let Some(disk_path) = resolve_loose_file(dir, key.as_ref()) {
                            return Ok((candidates[orig_idx].as_ref(), fs::read(disk_path)?));
                        }
                    }
                }
                LayerIndex::Pk3(idx) => {
                    if !self.active_pk3_mask.get(idx).copied().unwrap_or(false) {
                        continue;
                    }
                    let pk3 = &self.pk3_layers[idx];
                    for &(orig_idx, ref key) in &normalized {
                        if let Some(&zip_index) = pk3.entries.get(key.as_ref()) {
                            let bytes = read_pk3_entry(pk3, zip_index)?;
                            self.record_pk3_referenced(pk3, key.as_ref());
                            return Ok((candidates[orig_idx].as_ref(), bytes));
                        }
                    }
                }
            }
        }

        Err(VfsError::NotFound(normalized[0].1.as_ref().to_owned()))
    }

    #[inline]
    fn record_pk3_referenced(&self, pk3: &Pk3Layer, normalized: &str) {
        // Client-managed texture packs are unknown to servers: reporting them in `cp` would get
        // the client kicked as unpure.
        if !pk3.is_client_managed
            && read_references_pak(normalized)
            && !pk3.referenced.load(Ordering::Acquire)
            && !pk3.referenced.swap(true, Ordering::AcqRel)
            && let Ok(mut pure) = self.pure.write()
        {
            pure.record_referenced_pak(pk3.info.checksum, pk3.info.pure_checksum);
        }
    }

    /// Read a UTF-8 text file from the highest-precedence active layer.
    pub fn read_string(&self, path: &str) -> Result<String, VfsError> {
        let bytes = self.read_bytes(path)?;
        utf8(path, bytes)
    }

    /// Read a W:ET text file from the highest-precedence active layer, decoding valid UTF-8
    /// zero-copy and falling back to Windows-1252 for legacy game assets (`.arena`, `.campaign`,
    /// `.cfg`, `_loc.dat`, etc.).
    pub fn read_text(&self, path: &str) -> Result<String, VfsError> {
        let bytes = self.read_bytes(path)?;
        Ok(crate::text::decode_et_text_owned(bytes))
    }

    /// Read a file's raw bytes from base `etmain` layers only (stock `pak0..pak2` / `mp_bin`,
    /// client-managed packs, and loose `etmain/` directories when unpure), excluding `<fs_game>` /
    /// `<fs_basegame>` mod layers, quarantined `dlcache` archives, and non-stock third-party
    /// `.pk3`s in `etmain/`.
    ///
    /// Used for menus and non-HUD UI assets so game mods cannot reskin or hijack ETGold's menus,
    /// branding, sounds, fonts, or translations. Never mutates `referenced_paks`.
    pub fn read_base_bytes(&self, path: &str) -> Result<Vec<u8>, VfsError> {
        let normalized = normalize_vfs_path_cow(path)?;
        let key: &str = &normalized;

        for &layer in &self.ordered_layers {
            match layer {
                LayerIndex::Dir(idx) => {
                    let dir = &self.dir_layers[idx];
                    if self.is_pure || !dir.tier.is_etmain() {
                        continue;
                    }
                    if let Some(disk_path) = resolve_loose_file(dir, key) {
                        return Ok(fs::read(disk_path)?);
                    }
                }
                LayerIndex::Pk3(idx) => {
                    let pk3 = &self.pk3_layers[idx];
                    if !pk3.is_base_game_layer() {
                        continue;
                    }
                    if let Some(&zip_index) = pk3.entries.get(key) {
                        return read_pk3_entry(pk3, zip_index);
                    }
                }
            }
        }

        Err(VfsError::NotFound(normalized.into_owned()))
    }

    /// Read a UTF-8 text file from base `etmain` layers only (excluding game mods and third-party
    /// `.pk3` archives).
    pub fn read_base_string(&self, path: &str) -> Result<String, VfsError> {
        let bytes = self.read_base_bytes(path)?;
        utf8(path, bytes)
    }

    /// Read a W:ET text file from base `etmain` layers only, decoding valid UTF-8 zero-copy and
    /// falling back to Windows-1252 for legacy game assets.
    pub fn read_base_text(&self, path: &str) -> Result<String, VfsError> {
        let bytes = self.read_base_bytes(path)?;
        Ok(crate::text::decode_et_text_owned(bytes))
    }

    /// Reads the highest-precedence match among `candidates` from base `etmain` layers only
    /// (excluding game mods, quarantined `dlcache` archives, and non-stock third-party `.pk3`s).
    ///
    /// Evaluates base layers in precedence order first, breaking ties within a layer by
    /// `candidates` order. Never mutates `referenced_paks`.
    pub fn read_first_base_by_layer_precedence<'a, S: AsRef<str>>(
        &self,
        candidates: &'a [S],
    ) -> Result<(&'a str, Vec<u8>), VfsError> {
        let normalized = normalize_candidates(candidates)?;

        for &layer in &self.ordered_layers {
            match layer {
                LayerIndex::Dir(idx) => {
                    let dir = &self.dir_layers[idx];
                    if self.is_pure || !dir.tier.is_etmain() {
                        continue;
                    }
                    for &(orig_idx, ref key) in &normalized {
                        if let Some(disk_path) = resolve_loose_file(dir, key.as_ref()) {
                            return Ok((candidates[orig_idx].as_ref(), fs::read(disk_path)?));
                        }
                    }
                }
                LayerIndex::Pk3(idx) => {
                    let pk3 = &self.pk3_layers[idx];
                    if !pk3.is_base_game_layer() {
                        continue;
                    }
                    for &(orig_idx, ref key) in &normalized {
                        if let Some(&zip_index) = pk3.entries.get(key.as_ref()) {
                            let bytes = read_pk3_entry(pk3, zip_index)?;
                            return Ok((candidates[orig_idx].as_ref(), bytes));
                        }
                    }
                }
            }
        }

        Err(VfsError::NotFound(normalized[0].1.as_ref().to_owned()))
    }

    /// Returns `true` if `path` exists in any active layer (respecting `sv_pure 1`, `dlcache`
    /// quarantine, and map-pak scoping).
    ///
    /// Invalid paths return `false`.
    #[must_use]
    pub fn exists(&self, path: &str) -> bool {
        let Ok(normalized) = normalize_vfs_path_cow(path) else {
            return false;
        };
        let key: &str = &normalized;

        if self.is_pure {
            return self.pure_pk3_index.contains_key(key)
                || self.pure_exempt_loose_file(key).is_some();
        }

        self.pk3_index.contains_key(key)
            || self
                .dir_layers
                .iter()
                .any(|dir| resolve_loose_file(dir, key).is_some())
    }

    fn exists_in_any_unfiltered_layer(&self, normalized: &str) -> bool {
        self.pk3_layers
            .iter()
            .any(|pk3| pk3.entries.contains_key(normalized))
            || self
                .dir_layers
                .iter()
                .any(|dir| resolve_loose_file(dir, normalized).is_some())
    }
}

/// File extensions whose reads never mark a pak as referenced.
///
/// ET:Legacy `FS_FOpenFileReadDir` blacklist: these are loaded from every pk3 (`.campaign` only
/// counts while the client itself runs the campaign gametype, which a remote client never does).
/// `.etgfx` is etgold-only (#30): stock clients never read it, so reading it must not add a pak
/// to the `cp` list either.
const NON_REFERENCING_EXTENSIONS: [&str; 9] = [
    ".shader",
    ".etgfx",
    ".txt",
    ".cfg",
    ".config",
    ".bot",
    ".arena",
    ".menu",
    ".campaign",
];

/// Whether reading the normalized (lowercase) VFS path `normalized` from a pak marks that pak as
/// referenced (`FS_GENERAL_REF`) for the `cp` pure checksum list.
///
/// Mirrors `FS_FOpenFileReadDir`: shader scripts, text, configs, bot/arena/menu/campaign files,
/// the `qagame` module and anything under `levelshots` are loaded from all paks and so do not
/// count as a reference by themselves; real asset reads (BSP, models, textures, sounds, cgame /
/// ui modules) do.
pub(super) fn read_references_pak(normalized: &str) -> bool {
    if NON_REFERENCING_EXTENSIONS
        .iter()
        .any(|ext| normalized.ends_with(ext))
    {
        return false;
    }
    if normalized.contains("levelshots") {
        return false;
    }
    // `Sys_GetDLLName("qagame")`: `qagame.mp.<arch>.<ext>` (ET:Legacy) / `qagame_mp_<arch>.<ext>`
    // (2.60b), only at the archive root.
    let is_qagame_module = !normalized.contains('/')
        && (normalized.starts_with("qagame.mp.") || normalized.starts_with("qagame_mp_"));
    !is_qagame_module
}

/// `candidates` normalized, each paired with its index; invalid paths are skipped.
fn normalize_candidates<S: AsRef<str>>(
    candidates: &[S],
) -> Result<Vec<(usize, Cow<'_, str>)>, VfsError> {
    let normalized: Vec<_> = candidates
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            normalize_vfs_path_cow(c.as_ref())
                .ok()
                .map(|norm| (i, norm))
        })
        .collect();
    if normalized.is_empty() {
        return Err(VfsError::NotFound(String::new()));
    }
    Ok(normalized)
}

fn utf8(path: &str, bytes: Vec<u8>) -> Result<String, VfsError> {
    String::from_utf8(bytes).map_err(|source| VfsError::InvalidUtf8 {
        path: path.to_owned(),
        source,
    })
}
