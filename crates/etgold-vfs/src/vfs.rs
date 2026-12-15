//! Layered `.pk3` and loose-directory virtual filesystem matching W:ET search precedence.

use std::cmp::Ordering as CmpOrdering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};

use crate::pure::{PakInfo, PureState};

mod fingerprint;
mod list;
mod loose;
mod mount;
mod pk3;
mod read;
mod scope;

pub use fingerprint::disk_pak_fingerprint;
pub(crate) use pk3::collect_central_dir_crc_bytes;
use pk3::{ArchivePool, Pk3Layer};
pub use pk3::{
    MAX_PK3_ENTRIES, MAX_PK3_ENTRY_BYTES, pk3_file_checksum, read_pk3_archive_entry,
    read_pk3_archive_entry_capped,
};
pub use read::LayerPriority;

/// Configuration for mounting a Wolfenstein: Enemy Territory virtual filesystem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VfsConfig {
    /// Base installation directory containing `etmain/` (and optional `<fs_game>/`).
    pub base_path: PathBuf,
    /// User home/writable directory containing downloaded `.pk3`s and overrides.
    pub home_path: PathBuf,
    /// Active mod directory (e.g. `"etmain"`, `"legacy"`, `"etpro"`).
    pub fs_game: String,
    /// Optional `fs_basegame` layer searched between `<fs_game>` and `etmain` (ET:Legacy
    /// `FS_Startup`); ignored when empty or equal to `etmain` / `fs_game`.
    pub fs_basegame: Option<String>,
}

impl Default for VfsConfig {
    fn default() -> Self {
        Self {
            base_path: PathBuf::new(),
            home_path: PathBuf::new(),
            fs_game: "etmain".to_owned(),
            fs_basegame: None,
        }
    }
}

impl VfsConfig {
    /// Create a new [`VfsConfig`].
    #[must_use]
    pub fn new(
        base_path: impl Into<PathBuf>,
        home_path: impl Into<PathBuf>,
        fs_game: impl Into<String>,
    ) -> Self {
        Self {
            base_path: base_path.into(),
            home_path: home_path.into(),
            fs_game: fs_game.into(),
            fs_basegame: None,
        }
    }

    /// Sets the `fs_basegame` layer (an empty name clears it).
    #[must_use]
    pub fn with_base_game(mut self, fs_basegame: impl Into<String>) -> Self {
        let name = fs_basegame.into();
        self.fs_basegame = (!name.trim().is_empty()).then(|| name.trim().to_owned());
        self
    }
}

/// Precedence tiers in exact Wolfenstein: Enemy Territory search order (lower = higher priority).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum LayerTier {
    /// 1a. Unpacked files in `home_path/<fs_game>/`
    HomeGameDir,
    /// 1b. Unpacked files in `base_path/<fs_game>/`
    BaseGameDir,
    /// 2a. `.pk3` archives in `home_path/<fs_game>/` (reverse lexicographical)
    HomeGamePk3,
    /// 2b. `.pk3` archives in `base_path/<fs_game>/` (reverse lexicographical)
    BaseGamePk3,
    /// 2c. Unpacked files in `home_path/<fs_basegame>/`
    HomeBaseGameDir,
    /// 2d. Unpacked files in `base_path/<fs_basegame>/`
    BaseBaseGameDir,
    /// 2e. `.pk3` archives in `home_path/<fs_basegame>/` (reverse lexicographical)
    HomeBaseGamePk3,
    /// 2f. `.pk3` archives in `base_path/<fs_basegame>/` (reverse lexicographical)
    BaseBaseGamePk3,
    /// 3a. Unpacked files in `home_path/etmain/`
    HomeEtmainDir,
    /// 3b. Unpacked files in `base_path/etmain/`
    BaseEtmainDir,
    /// 3c. `.pk3` archives in `home_path/etmain/` (reverse lexicographical)
    HomeEtmainPk3,
    /// 3d. `.pk3` archives in `base_path/etmain/` (reverse lexicographical)
    BaseEtmainPk3,
}

impl LayerTier {
    #[inline]
    fn is_home_dir(self) -> bool {
        matches!(
            self,
            Self::HomeGameDir | Self::HomeBaseGameDir | Self::HomeEtmainDir
        )
    }

    #[inline]
    fn is_etmain(self) -> bool {
        matches!(
            self,
            Self::HomeEtmainDir | Self::BaseEtmainDir | Self::HomeEtmainPk3 | Self::BaseEtmainPk3
        )
    }
}

#[derive(Debug)]
struct DirLayer {
    tier: LayerTier,
    root: PathBuf,
    /// Normalized lowercase VFS relative path -> on-disk filesystem path, recursively indexed at
    /// mount time (skipping symlinks, root `.pk3`/`.pk3.tmp`, and root `dlcache/`).
    files: HashMap<String, PathBuf>,
    /// Normalized lowercase parent VFS dir (`""` for root) -> sorted immediate lowercase subdir
    /// names, indexed at mount time.
    subdirs: HashMap<String, Vec<String>>,
    /// Sorted direct `scripts/*.shader` loose files discovered at mount time, used to compute
    /// [`Vfs::shader_pak_signature`] without re-walking read-only base directories.
    shader_files: Vec<(String, PathBuf)>,
    /// Lowercase top-level subdirectory names present in `root` at mount time (O(1) fast-reject
    /// for missing static asset directories in `fs_homepath`).
    existing_top_dirs: HashSet<String>,
}

#[derive(Debug, Clone, Copy)]
enum LayerIndex {
    Dir(usize),
    Pk3(usize),
}

/// Layered virtual filesystem over loose directories and `.pk3` (ZIP) archives.
///
/// Only archive central directories are parsed at startup; file payloads are lazily read and
/// decompressed on demand. All lookups are case-insensitive and forward-slash normalized.
#[derive(Debug)]
pub struct Vfs {
    config: VfsConfig,
    /// Unpacked directory layers sorted by [`LayerTier`], shared across [`Vfs::rescoped`] views.
    dir_layers: Vec<Arc<DirLayer>>,
    /// Mounted `.pk3` archive layers sorted by `(tier, reverse lexicographical filename)`, shared
    /// across [`Vfs::rescoped`] views.
    pk3_layers: Vec<Arc<Pk3Layer>>,
    /// Per-instance keyed `pure_checksum` values parallel to `pk3_layers` (mutated by
    /// `rekey_paks` / `rekey_server_paks` without mutating shared `Arc<Pk3Layer>`s).
    pk3_pure_checksums: Vec<i32>,
    /// Per-instance referenced-pak flags parallel to `pk3_layers` (mutated atomically on reads
    /// without racing with other [`Vfs::rescoped`] instances).
    pk3_referenced: Vec<AtomicBool>,
    /// Precomputed unified precedence order indexing into `dir_layers` and `pk3_layers`.
    ordered_layers: Vec<LayerIndex>,
    /// O(1) lookup of each `dir_layers` entry's rank in `ordered_layers` (`usize::MAX` if absent).
    ordered_dir_ranks: Vec<usize>,
    /// O(1) lookup of each `pk3_layers` entry's rank in `ordered_layers` (`usize::MAX` if absent).
    ordered_pk3_ranks: Vec<usize>,
    /// Interned set of all normalized VFS paths across all mounted `.pk3` archives (shares
    /// `Arc<str>` allocations across archives and powers O(1) unfiltered existence checks).
    all_pk3_paths: Arc<HashSet<Arc<str>>>,
    /// Bounded LRU pool of open `.pk3` archive handles (keeps quarantined `dlcache` archives
    /// closed until read and caps open OS file descriptors), shared across [`Vfs::rescoped`].
    archive_pool: Arc<ArchivePool>,
    /// Per-layer active mask in unpure mode (parallel to `pk3_layers`).
    active_pk3_mask: Vec<bool>,
    /// Merged overlay index mapping interned normalized VFS path -> winning `(pk3_idx, zip_index)`
    /// across all currently active unpure `.pk3` archives in precedence order.
    pk3_index: HashMap<Arc<str>, (usize, usize)>,
    /// `true` when `pk3_index` must be rebuilt before unpure reads (skipped while `is_pure`).
    pk3_index_dirty: bool,
    /// Precomputed indices into `pk3_layers` in `sv_paks` server precedence order that are active
    /// for asset reads (excludes unreferenced custom map paks when `sv_referencedPaks` is set).
    pure_pk3_indices: Vec<usize>,
    /// O(1) lookup of each `pk3_layers` entry's rank in `pure_pk3_indices` (`usize::MAX` if
    /// inactive in pure mode).
    pure_pk3_ranks: Vec<usize>,
    /// Per-layer active mask in pure mode (parallel to `pk3_layers`).
    pure_pk3_mask: Vec<bool>,
    /// All `sv_paks`-authorized `.pk3` indices (including unreferenced map paks), used so server
    /// map discovery (e.g. Call Vote -> Map) still sees every map hosted by the server.
    pure_all_pk3_indices: Vec<usize>,
    /// Merged overlay index mapping interned normalized VFS path -> winning `(pk3_idx, zip_index)`
    /// across active `sv_paks`-authorized `.pk3` archives in server precedence order.
    pure_pk3_index: HashMap<Arc<str>, (usize, usize)>,
    /// Server-announced `sv_referencedPaks` used to activate referenced `dlcache` paks and filter
    /// unrelated custom map paks on `sv_pure 0` servers and demos.
    server_referenced_paks: Vec<i32>,
    /// Normalized `"maps/<stem>.bsp"` path for the active server/demo/local map scope, if any.
    active_map_bsp: Option<String>,
    /// `true` when configured for a connected server or demo (rather than offline/menu browsing).
    server_scoped: bool,
    /// Cached `sv_pure 1` flag (kept in sync with `pure` on `&mut self` updates).
    is_pure: bool,
    /// `sv_pure 1` enforcement and referenced pak state.
    pure: RwLock<PureState>,
    /// On-disk `.pk3` metadata fingerprint `(path, size, mtime)` captured at mount time so callers
    /// can check whether [`Self::rescoped`] is valid without re-indexing archives.
    disk_pak_fingerprint: u64,
    /// Client-managed texture-pack `.pk3` paths passed to [`Self::mount_with_home_etmain_paks`].
    client_managed_paks: Arc<[PathBuf]>,
    /// Precomputed non-zero signature returned in O(1) by [`Self::active_layer_signature`].
    active_layer_sig: u64,
}

impl Vfs {
    #[inline]
    pub(super) fn pak_info_at(&self, idx: usize) -> PakInfo {
        let mut info = self.pk3_layers[idx].info.clone();
        if let Some(&pure_checksum) = self.pk3_pure_checksums.get(idx) {
            info.pure_checksum = pure_checksum;
        }
        info
    }

    /// Returns the configuration this VFS was mounted with.
    #[must_use]
    pub fn config(&self) -> &VfsConfig {
        &self.config
    }
}

pub(super) fn is_pk3_file(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("pk3"))
}

fn canonical_or_owned(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[inline]
pub(crate) fn cmp_ascii_ci(a: &str, b: &str) -> CmpOrdering {
    for (&ab, &bb) in a.as_bytes().iter().zip(b.as_bytes().iter()) {
        match ab.to_ascii_lowercase().cmp(&bb.to_ascii_lowercase()) {
            CmpOrdering::Equal => {}
            ord => return ord,
        }
    }
    a.len().cmp(&b.len())
}

#[cfg(test)]
mod tests;
