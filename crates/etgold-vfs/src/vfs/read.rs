//! File reads and existence checks across the active layers.

use std::borrow::Cow;
use std::fs;
use std::path::Path;
use std::sync::atomic::Ordering;

use super::loose::resolve_loose_file;
use super::pk3::read_pk3_entry;
use super::{LayerIndex, Vfs};
use crate::error::VfsError;
use crate::path::normalize_vfs_path_cow;

/// Search-priority rank of a resolved VFS entry within the active layer stack.
///
/// Lower [`LayerPriority::rank`] means higher precedence (earlier in W:ET search order, or
/// earlier in `sv_paks` when `sv_pure 1` is active). Two entries with the same priority come from
/// the same active layer (for example `medpack.md3` and `medpack.glb` inside the same `.pk3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayerPriority {
    rank: usize,
}

impl LayerPriority {
    /// Returns `true` if `self` has the same or higher search priority than `other`.
    #[inline]
    #[must_use]
    pub const fn is_at_least(self, other: Self) -> bool {
        self.rank <= other.rank
    }

    /// Zero-based search-order rank (`0` = highest precedence active layer).
    #[inline]
    #[must_use]
    pub const fn rank(self) -> usize {
        self.rank
    }
}

#[inline]
fn fnv1a_update(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

#[inline]
fn hash_pk3_entry(checksum: i32, zip_index: usize, key: &str) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    h = fnv1a_update(h, b"P");
    h = fnv1a_update(h, &checksum.to_le_bytes());
    h = fnv1a_update(h, &(zip_index as u64).to_le_bytes());
    h = fnv1a_update(h, key.as_bytes());
    h | 1
}

fn hash_loose_file(disk_path: &Path, key: &str) -> Option<u64> {
    let meta = fs::metadata(disk_path).ok()?;
    let len = meta.len();
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0u64, |d| d.as_secs());
    let mut h = 0xcbf2_9ce4_8422_2325_u64;
    h = fnv1a_update(h, b"L");
    h = fnv1a_update(h, &len.to_le_bytes());
    h = fnv1a_update(h, &mtime.to_le_bytes());
    h = fnv1a_update(h, key.as_bytes());
    Some(h | 1)
}

impl Vfs {
    /// Loose `.cfg` file (and its `dir_layers` index) for `normalized` while `sv_pure 1` is active
    /// (`FS_FOpenFileReadDir` lets config files come from the directory tree on pure servers,
    /// after the pure paks `FS_ReorderPurePaks` moved to the front). Directory layers keep their
    /// usual precedence: `fs_homepath/<fs_game>`, `fs_basepath/<fs_game>`, then the `etmain`
    /// folders.
    fn pure_exempt_loose_file(&self, normalized: &str) -> Option<(usize, Cow<'_, Path>)> {
        if !normalized.ends_with(".cfg") {
            return None;
        }
        self.dir_layers
            .iter()
            .enumerate()
            .find_map(|(idx, dir)| resolve_loose_file(dir, normalized).map(|p| (idx, p)))
    }

    #[inline]
    fn ordered_dir_rank(&self, dir_idx: usize) -> usize {
        self.ordered_dir_ranks
            .get(dir_idx)
            .copied()
            .unwrap_or(usize::MAX)
    }

    #[inline]
    fn ordered_pk3_rank(&self, pk3_idx: usize) -> usize {
        self.ordered_pk3_ranks
            .get(pk3_idx)
            .copied()
            .unwrap_or(usize::MAX)
    }

    #[inline]
    fn pure_pk3_rank(&self, pk3_idx: usize) -> usize {
        self.pure_pk3_ranks
            .get(pk3_idx)
            .copied()
            .unwrap_or(usize::MAX)
    }

    /// Returns a stable, per-file source provenance hash for `path` based strictly on the winning
    /// `.pk3` archive checksum + entry index (or loose file path + size + mtime), independent of
    /// unrelated active `.pk3` layers.
    ///
    /// Disk texture caches use this instead of [`Self::active_layer_signature`] so stock textures
    /// from `pak0.pk3` share a single cache entry across every custom map instead of duplicating
    /// per-map.
    #[must_use]
    pub fn file_source_fingerprint(&self, path: &str) -> Option<u64> {
        let normalized = normalize_vfs_path_cow(path).ok()?;
        let key: &str = &normalized;

        if self.is_pure {
            if let Some(&(idx, zip_index)) = self.pure_pk3_index.get(key) {
                let pk3 = &self.pk3_layers[idx];
                return Some(hash_pk3_entry(pk3.info.checksum, zip_index, key));
            }
            if let Some((_, disk_path)) = self.pure_exempt_loose_file(key) {
                return hash_loose_file(disk_path.as_ref(), key);
            }
            return None;
        }

        let pk3_hit = self.pk3_index.get(key).copied();
        for dir in &self.dir_layers {
            if let Some((pk3_idx, _)) = pk3_hit
                && dir.tier > self.pk3_layers[pk3_idx].tier
            {
                break;
            }
            if let Some(disk_path) = resolve_loose_file(dir, key) {
                return hash_loose_file(disk_path.as_ref(), key);
            }
        }
        if let Some((pk3_idx, zip_index)) = pk3_hit {
            let pk3 = &self.pk3_layers[pk3_idx];
            return Some(hash_pk3_entry(pk3.info.checksum, zip_index, key));
        }
        None
    }

    /// Returns the per-file source provenance hash of the highest-precedence match among
    /// `candidates` (evaluating layers in exact [`Self::read_first_by_layer_precedence`] order,
    /// breaking ties within the same layer by `candidates` order).
    ///
    /// Disk texture caches use this alongside [`Self::read_first_by_layer_precedence`] so a
    /// higher-precedence pack overriding e.g. stock `.jpg`/`.tga` with `.webp`/`.png` never
    /// hits a stale cache entry fingerprinted from the lower-precedence stock file.
    #[must_use]
    pub fn fingerprint_first_by_layer_precedence<S: AsRef<str>>(
        &self,
        candidates: &[S],
    ) -> Option<u64> {
        let normalized = normalize_candidates(candidates).ok()?;

        if self.is_pure {
            let mut best_pk3: Option<(usize, usize, usize, usize)> = None;
            for (norm_idx, (_, key)) in normalized.iter().enumerate() {
                if let Some(&(pk3_idx, zip_index)) = self.pure_pk3_index.get(key.as_ref()) {
                    let rank = self.pure_pk3_rank(pk3_idx);
                    if best_pk3.is_none_or(|(best_rank, _, _, _)| rank < best_rank) {
                        best_pk3 = Some((rank, norm_idx, pk3_idx, zip_index));
                        if rank == 0 {
                            break;
                        }
                    }
                }
            }
            if let Some((_, norm_idx, pk3_idx, zip_index)) = best_pk3 {
                let (_, ref key) = normalized[norm_idx];
                let pk3 = &self.pk3_layers[pk3_idx];
                return Some(hash_pk3_entry(pk3.info.checksum, zip_index, key.as_ref()));
            }
            if normalized.iter().any(|(_, key)| key.ends_with(".cfg")) {
                for dir in &self.dir_layers {
                    for (_, key) in &normalized {
                        if key.ends_with(".cfg")
                            && let Some(disk_path) = resolve_loose_file(dir, key.as_ref())
                        {
                            return hash_loose_file(disk_path.as_ref(), key.as_ref());
                        }
                    }
                }
            }
            return None;
        }

        let mut best_pk3: Option<(usize, usize, usize, usize)> = None;
        for (norm_idx, (_, key)) in normalized.iter().enumerate() {
            if let Some(&(pk3_idx, zip_index)) = self.pk3_index.get(key.as_ref()) {
                let rank = self.ordered_pk3_rank(pk3_idx);
                if best_pk3.is_none_or(|(best_rank, _, _, _)| rank < best_rank) {
                    best_pk3 = Some((rank, norm_idx, pk3_idx, zip_index));
                }
            }
        }

        let pk3_rank_limit = best_pk3.map_or(usize::MAX, |(rank, _, _, _)| rank);
        for (dir_idx, dir) in self.dir_layers.iter().enumerate() {
            if self.ordered_dir_rank(dir_idx) >= pk3_rank_limit {
                break;
            }
            for (_, key) in &normalized {
                if let Some(disk_path) = resolve_loose_file(dir, key.as_ref()) {
                    return hash_loose_file(disk_path.as_ref(), key.as_ref());
                }
            }
        }

        if let Some((_, norm_idx, pk3_idx, zip_index)) = best_pk3 {
            let (_, ref key) = normalized[norm_idx];
            let pk3 = &self.pk3_layers[pk3_idx];
            return Some(hash_pk3_entry(pk3.info.checksum, zip_index, key.as_ref()));
        }

        None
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
        self.read_bytes_with_priority(path).map(|(bytes, _)| bytes)
    }

    /// Read a file's raw bytes together with its winning [`LayerPriority`].
    ///
    /// Follows the exact same resolution, `sv_pure 1`, and pak-reference rules as
    /// [`Self::read_bytes`].
    pub fn read_bytes_with_priority(
        &self,
        path: &str,
    ) -> Result<(Vec<u8>, LayerPriority), VfsError> {
        let normalized = normalize_vfs_path_cow(path)?;
        let key: &str = &normalized;

        if self.is_pure {
            if let Some(&(idx, zip_index)) = self.pure_pk3_index.get(key) {
                let pk3 = &self.pk3_layers[idx];
                let bytes = read_pk3_entry(&self.archive_pool, pk3, zip_index)?;
                self.record_pk3_referenced(idx, key);
                return Ok((
                    bytes,
                    LayerPriority {
                        rank: self.pure_pk3_rank(idx),
                    },
                ));
            }

            if let Some((dir_idx, disk_path)) = self.pure_exempt_loose_file(key) {
                return Ok((
                    fs::read(disk_path.as_ref())?,
                    LayerPriority {
                        rank: self.pure_pk3_indices.len() + dir_idx,
                    },
                ));
            }

            if self.exists_in_any_unfiltered_layer(key) {
                return Err(VfsError::PureViolation(normalized.into_owned()));
            }
            return Err(VfsError::NotFound(normalized.into_owned()));
        }

        let pk3_hit = self.pk3_index.get(key).copied();
        for (dir_idx, dir) in self.dir_layers.iter().enumerate() {
            if let Some((pk3_idx, _)) = pk3_hit
                && dir.tier > self.pk3_layers[pk3_idx].tier
            {
                break;
            }
            if let Some(disk_path) = resolve_loose_file(dir, key) {
                return Ok((
                    fs::read(disk_path.as_ref())?,
                    LayerPriority {
                        rank: self.ordered_dir_rank(dir_idx),
                    },
                ));
            }
        }
        if let Some((pk3_idx, zip_index)) = pk3_hit {
            let pk3 = &self.pk3_layers[pk3_idx];
            let bytes = read_pk3_entry(&self.archive_pool, pk3, zip_index)?;
            self.record_pk3_referenced(pk3_idx, key);
            return Ok((
                bytes,
                LayerPriority {
                    rank: self.ordered_pk3_rank(pk3_idx),
                },
            ));
        }

        Err(VfsError::NotFound(normalized.into_owned()))
    }

    /// Returns the winning [`LayerPriority`] of `path` across currently active layers, or `None`
    /// if `path` is invalid or absent from active layers (respecting `sv_pure 1`, `dlcache`
    /// quarantine, and map-pak scoping).
    #[must_use]
    pub fn priority(&self, path: &str) -> Option<LayerPriority> {
        let normalized = normalize_vfs_path_cow(path).ok()?;
        let key: &str = &normalized;

        if self.is_pure {
            if let Some(&(idx, _)) = self.pure_pk3_index.get(key) {
                return Some(LayerPriority {
                    rank: self.pure_pk3_rank(idx),
                });
            }
            if let Some((dir_idx, _)) = self.pure_exempt_loose_file(key) {
                return Some(LayerPriority {
                    rank: self.pure_pk3_indices.len() + dir_idx,
                });
            }
            return None;
        }

        let pk3_hit = self.pk3_index.get(key).copied();
        for (dir_idx, dir) in self.dir_layers.iter().enumerate() {
            if let Some((pk3_idx, _)) = pk3_hit
                && dir.tier > self.pk3_layers[pk3_idx].tier
            {
                break;
            }
            if resolve_loose_file(dir, key).is_some() {
                return Some(LayerPriority {
                    rank: self.ordered_dir_rank(dir_idx),
                });
            }
        }
        pk3_hit.map(|(pk3_idx, _)| LayerPriority {
            rank: self.ordered_pk3_rank(pk3_idx),
        })
    }

    /// Reads `override_path` if it exists in an active VFS layer at the same or higher search
    /// priority than every existing path in `base_paths` (or when none of `base_paths` exist).
    ///
    /// Respects `sv_pure 1`, `dlcache` quarantine, and map-pak scoping: a lower-priority override
    /// (or an unpure override under `sv_pure 1`) never shadows a higher-priority base asset.
    pub fn read_priority_override(
        &self,
        override_path: &str,
        base_paths: &[&str],
    ) -> Result<Option<Vec<u8>>, VfsError> {
        let Some(override_prio) = self.priority(override_path) else {
            return Ok(None);
        };
        let highest_base = base_paths
            .iter()
            .filter_map(|p| self.priority(p))
            .min_by_key(|p| p.rank());
        if highest_base.is_some_and(|base| !override_prio.is_at_least(base)) {
            return Ok(None);
        }
        self.read_bytes(override_path).map(Some)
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
            // Query the merged pure index once per candidate (`O(C)`) and pick the minimum
            // `pure_pk3_rank`, breaking ties by earliest candidate order.
            let mut best_pk3: Option<(usize, usize, usize, usize)> = None;
            for (norm_idx, (_, key)) in normalized.iter().enumerate() {
                if let Some(&(pk3_idx, zip_index)) = self.pure_pk3_index.get(key.as_ref()) {
                    let rank = self.pure_pk3_rank(pk3_idx);
                    if best_pk3.is_none_or(|(best_rank, _, _, _)| rank < best_rank) {
                        best_pk3 = Some((rank, norm_idx, pk3_idx, zip_index));
                        if rank == 0 {
                            break;
                        }
                    }
                }
            }
            if let Some((_, norm_idx, pk3_idx, zip_index)) = best_pk3 {
                let (orig_idx, ref key) = normalized[norm_idx];
                let pk3 = &self.pk3_layers[pk3_idx];
                let bytes = read_pk3_entry(&self.archive_pool, pk3, zip_index)?;
                self.record_pk3_referenced(pk3_idx, key.as_ref());
                return Ok((candidates[orig_idx].as_ref(), bytes));
            }
            if normalized.iter().any(|(_, key)| key.ends_with(".cfg")) {
                for dir in &self.dir_layers {
                    for &(orig_idx, ref key) in &normalized {
                        if key.ends_with(".cfg")
                            && let Some(disk_path) = resolve_loose_file(dir, key.as_ref())
                        {
                            return Ok((
                                candidates[orig_idx].as_ref(),
                                fs::read(disk_path.as_ref())?,
                            ));
                        }
                    }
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

        // Unpure mode: query the merged active PK3 index once per candidate (`O(C)`) to find the
        // highest-precedence active PK3 hit, then check only loose directory layers that outrank
        // that PK3 hit.
        let mut best_pk3: Option<(usize, usize, usize, usize)> = None;
        for (norm_idx, (_, key)) in normalized.iter().enumerate() {
            if let Some(&(pk3_idx, zip_index)) = self.pk3_index.get(key.as_ref()) {
                let rank = self.ordered_pk3_rank(pk3_idx);
                if best_pk3.is_none_or(|(best_rank, _, _, _)| rank < best_rank) {
                    best_pk3 = Some((rank, norm_idx, pk3_idx, zip_index));
                }
            }
        }

        let pk3_rank_limit = best_pk3.map_or(usize::MAX, |(rank, _, _, _)| rank);
        for (dir_idx, dir) in self.dir_layers.iter().enumerate() {
            if self.ordered_dir_rank(dir_idx) >= pk3_rank_limit {
                break;
            }
            for &(orig_idx, ref key) in &normalized {
                if let Some(disk_path) = resolve_loose_file(dir, key.as_ref()) {
                    return Ok((candidates[orig_idx].as_ref(), fs::read(disk_path.as_ref())?));
                }
            }
        }

        if let Some((_, norm_idx, pk3_idx, zip_index)) = best_pk3 {
            let (orig_idx, ref key) = normalized[norm_idx];
            let pk3 = &self.pk3_layers[pk3_idx];
            let bytes = read_pk3_entry(&self.archive_pool, pk3, zip_index)?;
            self.record_pk3_referenced(pk3_idx, key.as_ref());
            return Ok((candidates[orig_idx].as_ref(), bytes));
        }

        Err(VfsError::NotFound(normalized[0].1.as_ref().to_owned()))
    }

    #[inline]
    fn record_pk3_referenced(&self, pk3_idx: usize, normalized: &str) {
        let pk3 = &self.pk3_layers[pk3_idx];
        // Client-managed texture packs are unknown to servers: reporting them in `cp` would get
        // the client kicked as unpure.
        if !pk3.is_client_managed
            && read_references_pak(normalized)
            && !self.pk3_referenced[pk3_idx].load(Ordering::Acquire)
            && !self.pk3_referenced[pk3_idx].swap(true, Ordering::AcqRel)
            && let Ok(mut pure) = self.pure.write()
        {
            pure.record_referenced_pak(pk3.info.checksum, self.pk3_pure_checksums[pk3_idx]);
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

    /// Returns `true` if `path` exists in any discoverable layer (looking past active map-pak
    /// scoping, e.g. for map-vote validation of other maps hosted on the server).
    #[must_use]
    pub fn exists_discoverable(&self, path: &str) -> bool {
        let Ok(normalized) = normalize_vfs_path_cow(path) else {
            return false;
        };
        let key: &str = &normalized;
        if self.is_pure {
            return self.pure_pk3_index.contains_key(key)
                || self
                    .pure_all_pk3_indices
                    .iter()
                    .any(|&idx| self.pk3_layers[idx].entries.contains_key(key))
                || self.pure_exempt_loose_file(key).is_some();
        }
        self.all_pk3_paths.contains(key)
            || self
                .dir_layers
                .iter()
                .any(|dir| resolve_loose_file(dir, key).is_some())
    }

    /// Read a file's raw bytes looking past active map-pak scoping (e.g. `scripts/<map>.arena` or
    /// `maps/<map>.egw` for map-vote metadata while another map is active).
    ///
    /// Never mutates `referenced_paks`, so inspecting another map's `.arena` or manifest does not
    /// force clients on the current map to download unrelated custom map archives.
    pub fn read_discoverable_bytes(&self, path: &str) -> Result<Vec<u8>, VfsError> {
        let normalized = normalize_vfs_path_cow(path)?;
        let key: &str = &normalized;

        if self.is_pure {
            for &idx in &self.pure_all_pk3_indices {
                let pk3 = &self.pk3_layers[idx];
                if let Some(&zip_index) = pk3.entries.get(key) {
                    return read_pk3_entry(&self.archive_pool, pk3, zip_index);
                }
            }
            if let Some((_, disk_path)) = self.pure_exempt_loose_file(key) {
                return Ok(fs::read(disk_path.as_ref())?);
            }
            return Err(VfsError::NotFound(normalized.into_owned()));
        }

        for &layer in &self.ordered_layers {
            match layer {
                LayerIndex::Dir(idx) => {
                    if let Some(disk_path) = resolve_loose_file(&self.dir_layers[idx], key) {
                        return Ok(fs::read(disk_path.as_ref())?);
                    }
                }
                LayerIndex::Pk3(idx) => {
                    let pk3 = &self.pk3_layers[idx];
                    if !pk3.quarantined
                        && let Some(&zip_index) = pk3.entries.get(key)
                    {
                        return read_pk3_entry(&self.archive_pool, pk3, zip_index);
                    }
                }
            }
        }
        for pk3 in &self.pk3_layers {
            if pk3.quarantined
                && let Some(&zip_index) = pk3.entries.get(key)
            {
                return read_pk3_entry(&self.archive_pool, pk3, zip_index);
            }
        }
        Err(VfsError::NotFound(normalized.into_owned()))
    }

    /// Read a W:ET text file looking past active map-pak scoping (e.g. `scripts/<map>.arena`),
    /// decoding UTF-8 with Windows-1252 fallback. Never mutates `referenced_paks`.
    pub fn read_discoverable_text(&self, path: &str) -> Result<String, VfsError> {
        let bytes = self.read_discoverable_bytes(path)?;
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
                        return Ok(fs::read(disk_path.as_ref())?);
                    }
                }
                LayerIndex::Pk3(idx) => {
                    let pk3 = &self.pk3_layers[idx];
                    if !pk3.is_base_game_layer() {
                        continue;
                    }
                    if let Some(&zip_index) = pk3.entries.get(key) {
                        return read_pk3_entry(&self.archive_pool, pk3, zip_index);
                    }
                }
            }
        }

        Err(VfsError::NotFound(normalized.into_owned()))
    }

    /// Reads `path` from unpacked directory layers only (the `fs_homepath` / `fs_basepath` game
    /// folders in search order), never from `.pk3` archives and regardless of `sv_pure`.
    ///
    /// For files that run with local trust, such as configs executed by `exec`: any mounted
    /// archive (community map paks included) could otherwise supply them. Never mutates
    /// `referenced_paks`.
    pub fn read_loose_bytes(&self, path: &str) -> Result<Vec<u8>, VfsError> {
        let normalized = normalize_vfs_path_cow(path)?;
        for dir in &self.dir_layers {
            if let Some(disk_path) = resolve_loose_file(dir, &normalized) {
                return Ok(fs::read(disk_path.as_ref())?);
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
                            return Ok((
                                candidates[orig_idx].as_ref(),
                                fs::read(disk_path.as_ref())?,
                            ));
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
                            let bytes = read_pk3_entry(&self.archive_pool, pk3, zip_index)?;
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
        self.all_pk3_paths.contains(normalized)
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
/// `.etgfx` is etgold-only: stock clients never read it, so reading it must not add a pak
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
