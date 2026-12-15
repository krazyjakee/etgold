use std::collections::BTreeSet;
use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::path::DLCACHE_DIR;

use super::{DirLayer, LayerIndex, Vfs, VfsConfig, canonical_or_owned, is_pk3_file, loose};

impl Vfs {
    /// Stable non-zero content signature over the mounted roots, game dirs, `sv_pure` mode, and
    /// active layers (in precedence order).
    ///
    /// Asset caches key invalidation on this signature instead of `Arc::as_ptr` so
    /// [`Self::rescoped`] map changes that keep the same active layer stack preserve cached
    /// textures, characters, weapons, models, and sounds across map switches while still
    /// invalidating whenever a mod, `sv_pure` manifest, or custom map `.pk3` changes.
    #[must_use]
    pub const fn active_layer_signature(&self) -> u64 {
        self.active_layer_sig
    }

    pub(super) fn refresh_active_layer_signature(&mut self) {
        self.active_layer_sig = self.compute_active_layer_signature();
    }

    pub(super) fn compute_active_layer_signature(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.config.base_path.hash(&mut hasher);
        self.config.home_path.hash(&mut hasher);
        self.config.fs_game.to_ascii_lowercase().hash(&mut hasher);
        self.config
            .fs_basegame
            .as_deref()
            .map(str::to_ascii_lowercase)
            .hash(&mut hasher);
        self.is_pure.hash(&mut hasher);
        if self.is_pure {
            for &idx in &self.pure_pk3_indices {
                let pk3 = &self.pk3_layers[idx];
                b'P'.hash(&mut hasher);
                pk3.info.path.hash(&mut hasher);
                pk3.info.checksum.hash(&mut hasher);
            }
        } else {
            for &layer in &self.ordered_layers {
                match layer {
                    LayerIndex::Dir(idx) => {
                        let dir = &self.dir_layers[idx];
                        b'D'.hash(&mut hasher);
                        dir.root.hash(&mut hasher);
                        dir.files.len().hash(&mut hasher);
                    }
                    LayerIndex::Pk3(idx) => {
                        if self.active_pk3_mask.get(idx).copied().unwrap_or(false) {
                            let pk3 = &self.pk3_layers[idx];
                            b'P'.hash(&mut hasher);
                            pk3.info.path.hash(&mut hasher);
                            pk3.info.checksum.hash(&mut hasher);
                        }
                    }
                }
            }
        }
        hasher.finish() | 1
    }

    /// Stable non-zero content signature over the ordered active layers that contribute
    /// `scripts/*.shader` files.
    ///
    /// Used to cache parsed `ShaderLibrary` instances across map switches and [`Self::rescoped`]
    /// transitions whenever the ordered shader-bearing pak set (and any loose `scripts/*.shader`
    /// files in unpure mode) is unchanged.
    #[must_use]
    pub fn shader_pak_signature(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.is_pure.hash(&mut hasher);
        if self.is_pure {
            for &idx in &self.pure_pk3_indices {
                let pk3 = &self.pk3_layers[idx];
                if pk3.has_shader_scripts {
                    b'P'.hash(&mut hasher);
                    pk3.info.path.hash(&mut hasher);
                    pk3.info.checksum.hash(&mut hasher);
                }
            }
        } else {
            for &layer in &self.ordered_layers {
                match layer {
                    LayerIndex::Dir(idx) => {
                        hash_loose_shader_files(&self.dir_layers[idx], &mut hasher);
                    }
                    LayerIndex::Pk3(idx) => {
                        if self.active_pk3_mask.get(idx).copied().unwrap_or(false) {
                            let pk3 = &self.pk3_layers[idx];
                            if pk3.has_shader_scripts {
                                b'P'.hash(&mut hasher);
                                pk3.info.path.hash(&mut hasher);
                                pk3.info.checksum.hash(&mut hasher);
                            }
                        }
                    }
                }
            }
        }
        hasher.finish() | 1
    }

    /// On-disk `.pk3` metadata fingerprint `(path, size, mtime)` recorded when this VFS was
    /// mounted (or last hot-mounted via [`Self::mount_pk3`]).
    #[must_use]
    pub const fn disk_pak_fingerprint(&self) -> u64 {
        self.disk_pak_fingerprint
    }

    /// Returns `true` when `target_config` and `extra_paks` match this VFS's roots, game dirs, and
    /// on-disk `.pk3` metadata fingerprint `(path, size, mtime)`, so [`Self::rescoped`] can be
    /// used instead of re-opening and re-indexing every `.pk3` archive.
    #[must_use]
    pub fn can_rescope_for(&self, target_config: &VfsConfig, extra_paks: &[PathBuf]) -> bool {
        if self.config.base_path != target_config.base_path
            || self.config.home_path != target_config.home_path
            || !self
                .config
                .fs_game
                .eq_ignore_ascii_case(&target_config.fs_game)
        {
            return false;
        }
        let target_base = normalized_base_game(target_config);
        let current_base = self
            .config
            .fs_basegame
            .as_deref()
            .map(str::to_ascii_lowercase);
        if current_base != target_base {
            return false;
        }
        self.disk_pak_fingerprint != 0
            && self.disk_pak_fingerprint == disk_pak_fingerprint(target_config, extra_paks)
    }
}

/// Computes a lightweight metadata fingerprint `(path, byte_len, mtime_nanos)` over all `.pk3`
/// archives visible to `config` (including `<fs_game>`, `<fs_basegame>`, `etmain`, their home
/// `dlcache/` folders, and client-managed `extra_paks`) using only directory listings and `stat`
/// metadata — never opening or parsing any `.pk3` archive.
#[must_use]
pub fn disk_pak_fingerprint(config: &VfsConfig, extra_paks: &[PathBuf]) -> u64 {
    let mut hasher = DefaultHasher::new();
    let game_lower = config.fs_game.trim().to_ascii_lowercase();
    let base_game = normalized_base_game(config);
    config.base_path.hash(&mut hasher);
    config.home_path.hash(&mut hasher);
    game_lower.hash(&mut hasher);
    base_game.hash(&mut hasher);

    let mut entries: Vec<(PathBuf, u64, u128)> = Vec::new();
    let mut scan_dir = |dir: &Path| {
        let Ok(read_dir) = fs::read_dir(dir) else {
            return;
        };
        for entry in read_dir.flatten() {
            let path = entry.path();
            if !is_pk3_file(&path) {
                continue;
            }
            if let Some((len, mtime)) = file_meta_stamp(&path) {
                entries.push((canonical_or_owned(&path), len, mtime));
            }
        }
    };
    let mut scan_game = |root: &Path, game: &str, check_dlcache: bool| {
        if root.as_os_str().is_empty() {
            return;
        }
        let game_path = root.join(game);
        if !game_path.is_dir() {
            return;
        }
        scan_dir(&game_path);
        if check_dlcache {
            let dlcache = game_path.join(DLCACHE_DIR);
            if dlcache.is_dir() {
                scan_dir(&dlcache);
            }
        }
    };

    if game_lower != "etmain" && !game_lower.is_empty() {
        scan_game(&config.home_path, config.fs_game.trim(), true);
        scan_game(&config.base_path, config.fs_game.trim(), false);
    }
    if let Some(bg) = config
        .fs_basegame
        .as_deref()
        .map(str::trim)
        .filter(|_| base_game.is_some())
    {
        scan_game(&config.home_path, bg, true);
        scan_game(&config.base_path, bg, false);
    }
    scan_game(&config.home_path, "etmain", true);
    scan_game(&config.base_path, "etmain", false);

    for extra in extra_paks {
        if let Some((len, mtime)) = file_meta_stamp(extra) {
            entries.push((canonical_or_owned(extra), len, mtime));
        }
    }

    entries.sort();
    entries.dedup();
    entries.hash(&mut hasher);
    hasher.finish() | 1
}

fn normalized_base_game(config: &VfsConfig) -> Option<String> {
    let raw = config.fs_basegame.as_deref()?.trim();
    if raw.is_empty()
        || raw.eq_ignore_ascii_case("etmain")
        || raw.eq_ignore_ascii_case(config.fs_game.trim())
    {
        return None;
    }
    Some(raw.to_ascii_lowercase())
}

fn file_meta_stamp(path: &Path) -> Option<(u64, u128)> {
    let meta = fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some((meta.len(), mtime))
}

fn hash_loose_shader_files(dir: &DirLayer, hasher: &mut DefaultHasher) {
    if !dir.tier.is_home_dir() {
        if dir.shader_files.is_empty() {
            return;
        }
        b'L'.hash(hasher);
        dir.root.hash(hasher);
        for (vfs_path, disk_path) in &dir.shader_files {
            vfs_path.hash(hasher);
            file_meta_stamp(disk_path).hash(hasher);
        }
        return;
    }
    let mut files = BTreeSet::new();
    loose::collect_loose_dir_files(dir, "scripts", Some(".shader"), false, &mut files);
    if files.is_empty() {
        return;
    }
    b'L'.hash(hasher);
    dir.root.hash(hasher);
    for vfs_path in files {
        vfs_path.hash(hasher);
        let stamp = loose::resolve_loose_file(dir, &vfs_path)
            .and_then(|disk_path| file_meta_stamp(disk_path.as_ref()));
        stamp.hash(hasher);
    }
}
