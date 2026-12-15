//! `sv_pure 1`, server/demo and local map scoping: which mounted `.pk3`s are active, plus the
//! pure-checksum (`cp`) handshake built from the paks referenced so far.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::loose::resolve_loose_file;
use super::pk3::Pk3Layer;
use super::{Vfs, canonical_or_owned};
use crate::checksum::com_block_checksum_key;
use crate::pure::PakInfo;

impl Vfs {
    /// Enable or update `sv_pure 1` enforcement and recompute `pure_checksum` for all loaded paks.
    pub fn set_pure_server(
        &mut self,
        checksum_feed: u32,
        sv_paks: &[i32],
        sv_pak_names: &[String],
    ) {
        self.set_pure_server_with_referenced(checksum_feed, sv_paks, sv_pak_names, &[], None);
    }

    /// Enable or update `sv_pure 1` enforcement with optional `sv_referencedPaks` and `active_map`
    /// map-pak scoping.
    ///
    /// When `sv_referenced_paks` is non-empty or `active_map` is `Some`, custom map `.pk3`s
    /// (archives containing `maps/*.bsp` other than stock `pak0..pak2`/`mp_bin` and mod binary
    /// paks) that are neither in `sv_referenced_paks` nor shipping `active_map` are excluded from
    /// active reads and shader enumeration so seasonal/custom maps hosted on the same server
    /// cannot override stock textures, models, or shaders on other maps.
    pub fn set_pure_server_with_referenced(
        &mut self,
        checksum_feed: u32,
        sv_paks: &[i32],
        sv_pak_names: &[String],
        sv_referenced_paks: &[i32],
        active_map: Option<&str>,
    ) {
        self.rekey_paks(checksum_feed);
        if let Ok(mut pure) = self.pure.write() {
            pure.set_pure_server_with_referenced(
                checksum_feed,
                sv_paks,
                sv_pak_names,
                sv_referenced_paks,
            );
        }
        self.is_pure = !sv_paks.is_empty();
        self.server_scoped = self.is_pure;
        self.server_referenced_paks.clear();
        self.active_map_bsp = active_map.and_then(normalize_map_bsp_path);
        self.rebuild_active_pk3_indices();
        self.rebuild_pure_pk3_indices();
        self.refresh_active_layer_signature();
        self.evict_inactive_quarantined_handles();
    }

    /// Configure `sv_pure 0` server or demo scoping from `sv_referencedPaks` and `active_map`.
    ///
    /// Activates quarantined `dlcache` archives whose checksum appears in `sv_referenced_paks`
    /// (or that supply `active_map` when no non-quarantined layer does) and excludes unrelated
    /// custom map `.pk3`s so downloaded or manually installed maps do not bleed assets into the
    /// active map.
    pub fn set_unpure_server_scope(
        &mut self,
        sv_referenced_paks: &[i32],
        active_map: Option<&str>,
    ) {
        self.leave_pure_mode();
        self.server_referenced_paks = sv_referenced_paks.to_vec();
        self.active_map_bsp = active_map.and_then(normalize_map_bsp_path);
        self.server_scoped = true;
        self.rebuild_active_pk3_indices();
        self.refresh_active_layer_signature();
        self.evict_inactive_quarantined_handles();
    }

    /// Scope an offline (unpure) VFS to a specific map (e.g. `/map radar` or Map Explorer), or
    /// pass `None` to return to unscoped menu mode.
    ///
    /// When `Some(map_name)` is set, unrelated custom map `.pk3`s are excluded from reads and
    /// shader loading, while a quarantined `dlcache` archive supplying `map_name` is activated if
    /// no regular layer already provides that BSP. Ignored while `sv_pure 1` is active.
    pub fn set_local_map_scope(&mut self, map_name: Option<&str>) {
        if self.is_pure {
            return;
        }
        self.server_referenced_paks.clear();
        self.server_scoped = false;
        self.active_map_bsp = map_name.and_then(normalize_map_bsp_path);
        self.rebuild_active_pk3_indices();
        self.refresh_active_layer_signature();
        self.evict_inactive_quarantined_handles();
    }

    /// Disable `sv_pure 1` enforcement and clear server/map scoping and tracked referenced paks.
    pub fn clear_pure_server(&mut self) {
        self.leave_pure_mode();
        self.server_scoped = false;
        self.server_referenced_paks.clear();
        self.active_map_bsp = None;
        self.rebuild_active_pk3_indices();
        self.refresh_active_layer_signature();
        self.evict_inactive_quarantined_handles();
    }

    /// Recomputes `pure_checksum` on every mounted `.pk3` using `checksum_feed` for a dedicated
    /// server without enabling client-side `sv_pure 1` filtering (`self.is_pure` stays `false`).
    ///
    /// Unlike [`Self::set_pure_server_with_referenced`], loose files (maps, mapscripts, Lua
    /// scripts, configs, admin/bot data) remain readable on the server and existing pak read
    /// references are preserved with updated `pure_checksum` values.
    pub fn rekey_server_paks(&mut self, checksum_feed: i32) {
        let feed = checksum_feed as u32;
        let prev_referenced = self.referenced_paks();
        for (idx, pak) in self.pk3_layers.iter().enumerate() {
            self.pk3_pure_checksums[idx] = com_block_checksum_key(&pak.crc_bytes, feed) as i32;
        }
        if let Ok(mut pure) = self.pure.write() {
            pure.set_pure_server_with_referenced(feed, &[], &[], &[]);
            for &checksum in &prev_referenced {
                if let Some((idx, pak)) = self
                    .pk3_layers
                    .iter()
                    .enumerate()
                    .find(|(_, p)| p.info.checksum == checksum)
                {
                    pure.record_referenced_pak(pak.info.checksum, self.pk3_pure_checksums[idx]);
                }
            }
        }
        self.is_pure = false;
        self.server_scoped = false;
        self.server_referenced_paks.clear();
        self.active_map_bsp = None;
        self.rebuild_active_pk3_indices();
        self.rebuild_pure_pk3_indices();
        self.refresh_active_layer_signature();
        self.evict_inactive_quarantined_handles();
    }

    /// Clears all tracked pak read references without modifying `sv_pure` mode or `checksum_feed`
    /// (`FS_ClearPakReferences`).
    pub fn clear_referenced_paks(&self) {
        // Keep the write lock until both representations have been reset.
        let mut state = self.pure.write();
        if let Ok(pure) = &mut state {
            pure.clear_referenced_paks();
        }
        for referenced in &self.pk3_referenced {
            referenced.store(false, Ordering::Release);
        }
    }

    /// Returns `true` if `sv_pure 1` enforcement is currently active.
    #[must_use]
    pub fn is_pure(&self) -> bool {
        self.is_pure
    }

    /// Returns `true` when this VFS is scoped to a connected server or demo.
    #[must_use]
    pub fn is_server_scoped(&self) -> bool {
        self.is_pure || self.server_scoped
    }

    /// Normalized `"maps/<stem>.bsp"` path currently scoped to this VFS, if any.
    #[must_use]
    pub fn active_map_scope(&self) -> Option<&str> {
        self.active_map_bsp.as_deref()
    }

    /// Returns `true` if applying a local map scope for `map_name` would change the set of active
    /// `.pk3` archives (e.g. excluding unrelated custom map paks or activating a `dlcache` map).
    ///
    /// Always returns `false` when already server/demo scoped, or when no custom/quarantined map
    /// pak would change activation state.
    #[must_use]
    pub fn needs_local_map_scope(&self, map_name: &str) -> bool {
        if self.is_server_scoped() {
            return false;
        }
        let Some(norm_bsp) = normalize_map_bsp_path(map_name) else {
            return false;
        };
        if self.active_map_bsp.as_deref() == Some(norm_bsp.as_str()) {
            return false;
        }
        let next_mask = self.compute_unpure_active_mask(&[], Some(norm_bsp.as_str()));
        next_mask != self.active_pk3_mask
    }

    /// Snapshot of all indexed `.pk3` archives in precedence order (including quarantined
    /// `dlcache` archives so checksum checks recognize already-downloaded paks).
    #[must_use]
    pub fn paks(&self) -> Vec<PakInfo> {
        (0..self.pk3_layers.len())
            .map(|idx| self.pak_info_at(idx))
            .collect()
    }

    /// Snapshot of all indexed `.pk3` archives in precedence order paired with whether each pak is
    /// currently active under the current `sv_pure`, `dlcache`, and map-scope state.
    #[must_use]
    pub fn pak_statuses(&self) -> Vec<(PakInfo, bool)> {
        (0..self.pk3_layers.len())
            .map(|idx| (self.pak_info_at(idx), self.is_layer_active(idx)))
            .collect()
    }

    /// Returns whether a `.pk3` at `path` is mounted and active in this VFS:
    /// - `None`: not mounted in this VFS
    /// - `Some(true)`: mounted and active
    /// - `Some(false)`: mounted, but currently inactive (`sv_pure 1`, quarantined in `dlcache`,
    ///   or excluded by map-pak scoping).
    #[must_use]
    pub fn is_pak_path_active(&self, path: &Path) -> Option<bool> {
        let target = canonical_or_owned(path);
        self.pk3_layers
            .iter()
            .enumerate()
            .find(|(_, p)| canonical_or_owned(&p.info.path) == target)
            .map(|(idx, _)| self.is_layer_active(idx))
    }

    #[inline]
    fn is_layer_active(&self, idx: usize) -> bool {
        if self.is_pure {
            self.pure_pk3_mask.get(idx).copied().unwrap_or(false)
        } else {
            self.active_pk3_mask.get(idx).copied().unwrap_or(false)
        }
    }

    /// Unkeyed checksums of paks referenced so far.
    #[must_use]
    pub fn referenced_paks(&self) -> Vec<i32> {
        self.pure
            .read()
            .map(|p| p.referenced_paks().to_vec())
            .unwrap_or_default()
    }

    /// Snapshot of non-quarantined, non-client-managed `.pk3` archives actually read since mount
    /// or the last [`Self::clear_referenced_paks`], deduplicated by checksum in W:ET search-path
    /// precedence order (`FS_ReferencedPakChecksums` / `FS_ReferencedPakNames`).
    #[must_use]
    pub fn referenced_pak_infos(&self) -> Vec<PakInfo> {
        let mut seen = HashSet::new();
        self.pk3_layers
            .iter()
            .enumerate()
            .filter(|&(idx, p)| {
                !p.quarantined
                    && !p.is_client_managed
                    && self.pk3_referenced[idx].load(Ordering::Acquire)
                    && seen.insert(p.info.checksum)
            })
            .map(|(idx, _)| self.pak_info_at(idx))
            .collect()
    }

    /// Space-separated `pure_checksum` values of referenced paks.
    #[must_use]
    pub fn referenced_pak_pure_checksums(&self) -> String {
        self.pure
            .read()
            .map(|p| p.referenced_pak_pure_checksums())
            .unwrap_or_default()
    }

    /// Return the keyed `pure_checksum` of the highest-precedence pure-authorized pak that ships
    /// a `cgame` module (`cgame.mp.*` / `cgame_mp_*`), used before `@` in `cp` pure responses.
    #[must_use]
    pub fn cgame_pak_pure_checksum(&self) -> Option<i32> {
        if !self.pure.read().ok()?.is_pure() {
            return None;
        }
        self.pure_module_pak_checksum(&["cgame.mp.", "cgame_mp_"])
    }

    /// Return the keyed `pure_checksum` of the highest-precedence pure-authorized pak that ships
    /// a `ui` module (`ui.mp.*` / `ui_mp_*`), used as the second token before `@` in `cp`.
    #[must_use]
    pub fn ui_pak_pure_checksum(&self) -> Option<i32> {
        if !self.pure.read().ok()?.is_pure() {
            return None;
        }
        self.pure_module_pak_checksum(&["ui.mp.", "ui_mp_"])
    }

    /// `pure_checksum` of the first pak in `sv_paks` precedence order that ships an archive-root
    /// module whose name starts with one of `prefixes` (entries in subdirectories do not count).
    fn pure_module_pak_checksum(&self, prefixes: &[&str]) -> Option<i32> {
        self.pure_pk3_indices
            .iter()
            .copied()
            .find(|&idx| {
                self.pk3_layers[idx]
                    .entries
                    .keys()
                    .any(|k| !k.contains('/') && prefixes.iter().any(|p| k.starts_with(p)))
            })
            .and_then(|idx| self.pk3_pure_checksums.get(idx).copied())
    }

    /// Format the client `cp` pure-checksum command from referenced paks, including `cgame` and
    /// `ui` pak pure checksums before `@` when pure mod paks ship them.
    #[must_use]
    pub fn build_cp_command(&self, server_id: i32) -> String {
        let cgame_pure = self.cgame_pak_pure_checksum();
        let ui_pure = self.ui_pak_pure_checksum();
        self.pure
            .read()
            .map(|p| p.build_cp_command_with_modules(server_id, cgame_pure, ui_pure))
            .unwrap_or_else(|_| format!("cp {server_id} @ 0"))
    }

    /// Re-keys every pak's `pure_checksum` with `checksum_feed` and forgets read references.
    fn rekey_paks(&mut self, checksum_feed: u32) {
        for (idx, pak) in self.pk3_layers.iter().enumerate() {
            self.pk3_pure_checksums[idx] =
                com_block_checksum_key(&pak.crc_bytes, checksum_feed) as i32;
            *self.pk3_referenced[idx].get_mut() = false;
        }
    }

    /// Drops `sv_pure 1` enforcement state (checksums keyed with feed `0`, empty pure indices).
    fn leave_pure_mode(&mut self) {
        let needs_rekey = self.pure.read().map_or(true, |p| p.checksum_feed() != 0);
        if needs_rekey {
            self.rekey_paks(0);
        } else {
            for referenced in &mut self.pk3_referenced {
                *referenced.get_mut() = false;
            }
        }
        if let Ok(mut pure) = self.pure.write() {
            pure.clear_pure_server();
        }
        self.is_pure = false;
        self.rebuild_pure_pk3_indices();
    }

    fn compute_unpure_active_mask(
        &self,
        referenced_paks: &[i32],
        active_map_bsp: Option<&str>,
    ) -> Vec<bool> {
        let referenced_paks: HashSet<_> = referenced_paks.iter().copied().collect();
        let map_scoping = active_map_bsp.is_some() || !referenced_paks.is_empty();
        // When the server already references a mounted pak supplying `active_map_bsp` (including a
        // freshly downloaded `dlcache` copy), never let an unreferenced local custom-map pak for
        // the same map stem stay active and shadow the server's revision.
        let referenced_has_map = active_map_bsp.is_some_and(|bsp| {
            self.pk3_layers
                .iter()
                .any(|pk3| referenced_paks.contains(&pk3.info.checksum) && pk3.has_map(bsp))
        });
        let regular_has_map = active_map_bsp.is_some_and(|bsp| {
            let egw = bsp.strip_suffix(".bsp").map(|stem| format!("{stem}.egw"));
            self.dir_layers.iter().any(|dir| {
                resolve_loose_file(dir, bsp).is_some()
                    || egw
                        .as_deref()
                        .is_some_and(|e| resolve_loose_file(dir, e).is_some())
            }) || self
                .pk3_layers
                .iter()
                .any(|pk3| !pk3.quarantined && pk3.has_map(bsp))
        });
        let mut activated_quarantined_map = false;
        let mut mask = Vec::with_capacity(self.pk3_layers.len());
        for pk3 in &self.pk3_layers {
            let active = if pk3.quarantined {
                if referenced_paks.contains(&pk3.info.checksum) {
                    true
                } else if !referenced_has_map
                    && !regular_has_map
                    && !activated_quarantined_map
                    && active_map_bsp.is_some_and(|bsp| pk3.has_map(bsp))
                {
                    activated_quarantined_map = true;
                    true
                } else {
                    false
                }
            } else if map_scoping && pk3.is_custom_map_pak {
                referenced_paks.contains(&pk3.info.checksum)
                    || (!referenced_has_map && active_map_bsp.is_some_and(|bsp| pk3.has_map(bsp)))
            } else {
                true
            };
            mask.push(active);
        }
        mask
    }

    pub(super) fn rebuild_active_pk3_indices(&mut self) {
        if self.is_pure {
            // Skip building the unused unpure overlay index while `sv_pure 1` is active; mark it
            // dirty so switching back to unpure mode rebuilds it lazily.
            self.active_pk3_mask.clear();
            self.pk3_index = HashMap::new();
            self.pk3_index_dirty = true;
            return;
        }
        let next_mask = self.compute_unpure_active_mask(
            &self.server_referenced_paks,
            self.active_map_bsp.as_deref(),
        );
        if !self.pk3_index_dirty && next_mask == self.active_pk3_mask {
            return;
        }
        self.active_pk3_mask = next_mask;
        let active = self
            .active_pk3_mask
            .iter()
            .enumerate()
            .filter_map(|(idx, &active)| active.then_some(idx));
        self.pk3_index = overlay_index(&self.pk3_layers, active);
        self.pk3_index_dirty = false;
    }

    pub(super) fn rebuild_pure_pk3_indices(&mut self) {
        self.pure_pk3_indices.clear();
        self.pure_pk3_ranks.clear();
        self.pure_all_pk3_indices.clear();
        self.pure_pk3_mask.clear();
        self.pure_pk3_index = HashMap::new();
        if !self.is_pure {
            return;
        }
        let Ok(pure) = self.pure.read() else {
            return;
        };
        // Server order wins. Within a checksum, keep every matching layer in mount order.
        // Taking each group once also handles repeated checksums in sv_paks.
        let mut by_checksum: HashMap<i32, Vec<usize>> = HashMap::new();
        for (idx, pk3) in self.pk3_layers.iter().enumerate() {
            by_checksum.entry(pk3.info.checksum).or_default().push(idx);
        }
        for checksum in pure.sv_paks() {
            if let Some(indices) = by_checksum.remove(checksum) {
                self.pure_all_pk3_indices.extend(indices);
            }
        }
        let sv_referenced: HashSet<_> = pure.sv_referenced_paks().iter().copied().collect();
        let filter_map_paks = !sv_referenced.is_empty() || self.active_map_bsp.is_some();
        let referenced_has_map = self.active_map_bsp.as_deref().is_some_and(|bsp| {
            self.pure_all_pk3_indices.iter().any(|&idx| {
                let pk3 = &self.pk3_layers[idx];
                sv_referenced.contains(&pk3.info.checksum) && pk3.has_map(bsp)
            })
        });
        self.pure_pk3_mask.resize(self.pk3_layers.len(), false);
        for &idx in &self.pure_all_pk3_indices {
            let pk3 = &self.pk3_layers[idx];
            let excluded_map_pak = filter_map_paks
                && pk3.is_custom_map_pak
                && !sv_referenced.contains(&pk3.info.checksum)
                && (referenced_has_map
                    || !self
                        .active_map_bsp
                        .as_deref()
                        .is_some_and(|bsp| pk3.has_map(bsp)));
            if excluded_map_pak {
                tracing::debug!(
                    pak = %pk3.info.name,
                    map = ?self.active_map_bsp,
                    "excluding unreferenced custom map pak in sv_pure 1 mode"
                );
                continue;
            }
            self.pure_pk3_indices.push(idx);
            self.pure_pk3_mask[idx] = true;
        }
        drop(pure);
        // Client-managed texture packs (images only, never reported to the server) stay active
        // as a cosmetic overlay: just above the stock base paks, so server mods and custom map
        // paks still win for any image they ship themselves.
        let overlay_at = self
            .pure_pk3_indices
            .iter()
            .position(|&idx| self.pk3_layers[idx].is_stock_base_pak)
            .unwrap_or(self.pure_pk3_indices.len());
        let overlays: Vec<usize> = self
            .pk3_layers
            .iter()
            .enumerate()
            .filter(|&(idx, pk3)| {
                pk3.is_client_managed && !pk3.quarantined && !self.pure_pk3_mask[idx]
            })
            .map(|(idx, _)| idx)
            .collect();
        for &idx in &overlays {
            self.pure_pk3_mask[idx] = true;
        }
        self.pure_pk3_indices
            .splice(overlay_at..overlay_at, overlays);
        self.pure_pk3_ranks
            .resize(self.pk3_layers.len(), usize::MAX);
        for (rank, &pk3_idx) in self.pure_pk3_indices.iter().enumerate() {
            self.pure_pk3_ranks[pk3_idx] = rank;
        }
        self.pure_pk3_index =
            overlay_index(&self.pk3_layers, self.pure_pk3_indices.iter().copied());
    }

    /// Closes open archive handles for quarantined `dlcache` paks that are no longer active.
    pub(super) fn evict_inactive_quarantined_handles(&self) {
        for (idx, pk3) in self.pk3_layers.iter().enumerate() {
            if pk3.quarantined && !self.is_layer_active(idx) {
                self.archive_pool.remove(pk3.id);
            }
        }
    }
}

/// Normalizes a map identifier (`"radar"`, `"maps/radar.bsp"`, `"maps/ironvalley.egw"`,
/// `"MAPS\\Radar"`) into a canonical lowercase `"maps/<stem>.bsp"` VFS key used for map scoping
/// (matching both `.bsp` and `.egw` archives), rejecting empty or traversal names.
fn normalize_map_bsp_path(map_name: &str) -> Option<String> {
    let trimmed = map_name.trim().replace('\\', "/");
    let lower = trimmed.to_ascii_lowercase();
    let stripped = lower.strip_prefix("maps/").unwrap_or(&lower);
    let stem = stripped
        .strip_suffix(".bsp")
        .or_else(|| stripped.strip_suffix(".egw"))
        .unwrap_or(stripped);
    if stem.is_empty() || stem.contains('/') || stem.contains("..") || stem.contains('\0') {
        return None;
    }
    Some(format!("maps/{stem}.bsp"))
}

/// Merged path -> `(pk3_idx, zip_index)` index over `order`, the first (highest-precedence)
/// archive shipping a path winning.
fn overlay_index(
    layers: &[Arc<Pk3Layer>],
    order: impl Iterator<Item = usize> + Clone,
) -> HashMap<Arc<str>, (usize, usize)> {
    let total_entries = order.clone().fold(0usize, |acc, idx| {
        acc.saturating_add(layers[idx].entries.len())
    });
    let mut index = HashMap::with_capacity(total_entries);
    for pk3_idx in order {
        for (path, &zip_index) in &layers[pk3_idx].entries {
            if !index.contains_key(path) {
                index.insert(Arc::clone(path), (pk3_idx, zip_index));
            }
        }
    }
    index
}
