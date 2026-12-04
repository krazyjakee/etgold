//! Layered `.pk3` and loose-directory virtual filesystem matching W:ET search precedence.

use std::cmp::Ordering as CmpOrdering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};
use std::time::UNIX_EPOCH;

use crate::error::VfsError;
use crate::path::{DLCACHE_DIR, validate_game_dir};
use crate::pure::{PakInfo, PureState};

mod list;
mod loose;
mod pk3;
mod read;
mod scope;

use pk3::{ArchivePool, MAX_OPEN_PK3_HANDLES, Pk3Layer, index_pk3};
pub use pk3::{MAX_PK3_ENTRY_BYTES, pk3_file_checksum};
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
    /// Precomputed indices into `pk3_layers` that are active in unpure mode (excludes quarantined
    /// `dlcache` archives and unrelated custom map paks when a map/server scope is active).
    active_pk3_indices: Vec<usize>,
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
    /// can check whether [`Self::rescoped`] is valid without re-indexing archives (#108).
    disk_pak_fingerprint: u64,
    /// Client-managed texture-pack `.pk3` paths passed to [`Self::mount_with_home_etmain_paks`].
    client_managed_paks: Arc<[PathBuf]>,
}

impl Vfs {
    /// Mount a layered VFS according to W:ET search precedence:
    /// 1. Unpacked files in `home_path/<fs_game>/`, then `base_path/<fs_game>/`
    /// 2. `.pk3` archives in `home_path/<fs_game>/`, then `base_path/<fs_game>/` in reverse
    ///    lexicographical order (`zzz.pk3` overrides `pak0.pk3`)
    /// 3. The optional `fs_basegame` folders, in the same order (ET:Legacy `FS_Startup`
    ///    adds them between `etmain` and `fs_game`; skipped when equal to either)
    /// 4. Unpacked files and `.pk3` archives in `home_path/etmain/`, then `base_path/etmain/`
    ///    in reverse lexicographical order.
    pub fn mount(config: VfsConfig) -> Result<Self, VfsError> {
        Self::mount_with_home_etmain_paks(config, &[])
    }

    /// Mounts a client-managed texture-pack PK3 group at the home `etmain` tier, using the
    /// archive names for normal precedence. Only image entries are indexed; on `sv_pure 1`
    /// servers the group stays active just above the stock base paks and is never reported in
    /// `referenced_paks`. Skips the group if it cannot be indexed in full.
    pub fn mount_with_home_etmain_paks(
        mut config: VfsConfig,
        paths: &[PathBuf],
    ) -> Result<Self, VfsError> {
        let game_dir = validate_game_dir(&config.fs_game)?;
        config.fs_game = game_dir.clone();
        let base_game = match config.fs_basegame.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() => Some(validate_game_dir(name)?),
            _ => None,
        }
        .filter(|b| !b.eq_ignore_ascii_case("etmain") && !b.eq_ignore_ascii_case(&game_dir));
        config.fs_basegame.clone_from(&base_game);

        let has_distinct_mod = !game_dir.eq_ignore_ascii_case("etmain");

        let mut dir_layers: Vec<Arc<DirLayer>> = Vec::new();
        let mut pk3_layers: Vec<Arc<Pk3Layer>> = Vec::new();
        let mut pk3_pure_checksums: Vec<i32> = Vec::new();
        let mut pk3_referenced: Vec<AtomicBool> = Vec::new();
        let mut all_pk3_paths: HashSet<Arc<str>> = HashSet::new();
        let archive_pool = Arc::new(ArchivePool::new(MAX_OPEN_PK3_HANDLES));
        let mut seen_dirs: HashSet<PathBuf> = HashSet::new();
        let mut seen_paks: HashSet<PathBuf> = HashSet::new();

        let mut mount_game_root = |root: &Path,
                                   game_name: &str,
                                   dir_tier: LayerTier,
                                   pk3_tier: LayerTier|
         -> Result<(), VfsError> {
            if root.as_os_str().is_empty() {
                return Ok(());
            }
            let game_path = root.join(game_name);
            if !game_path.is_dir() {
                return Ok(());
            }
            let canon_dir = canonical_or_owned(&game_path);
            if !seen_dirs.insert(canon_dir) {
                return Ok(());
            }

            let loose_index = loose::index_loose_dir(&game_path)?;
            let mut shader_files: Vec<(String, PathBuf)> = loose_index
                .files
                .iter()
                .filter(|(vfs_path, _)| {
                    list::matches_dir_and_ext(vfs_path, "scripts", Some(".shader"), false)
                })
                .map(|(vfs_path, disk_path)| (vfs_path.clone(), disk_path.clone()))
                .collect();
            shader_files.sort_by(|a, b| a.0.cmp(&b.0));
            dir_layers.push(Arc::new(DirLayer {
                tier: dir_tier,
                root: game_path.clone(),
                files: loose_index.files,
                subdirs: loose_index.subdirs,
                shader_files,
            }));

            let mut index_paks = |mut paths: Vec<PathBuf>, quarantined: bool| {
                // Reverse lexicographical order (case-insensitive, matching W:ET Q_stricmp).
                sort_pk3_paths_desc(&mut paths);
                for pk3_path in paths {
                    if !seen_paks.insert(canonical_or_owned(&pk3_path)) {
                        continue;
                    }
                    match index_pk3(
                        &pk3_path,
                        game_name,
                        pk3_tier,
                        0,
                        quarantined,
                        false,
                        &all_pk3_paths,
                    ) {
                        Ok((layer, open_archive)) => {
                            register_pk3_paths(&mut all_pk3_paths, &layer);
                            if let Some(archive) = open_archive {
                                archive_pool.insert_if_room(layer.id, archive);
                            }
                            pk3_pure_checksums.push(layer.info.pure_checksum);
                            pk3_referenced.push(AtomicBool::new(false));
                            pk3_layers.push(Arc::new(layer));
                        }
                        Err(err) => tracing::warn!(
                            path = %pk3_path.display(),
                            error = %err,
                            quarantined,
                            "skipping unreadable PK3 archive during VFS mount"
                        ),
                    }
                }
            };
            index_paks(loose_index.pk3_paths, false);

            // Index quarantined autodownloads under `<homepath>/<game>/dlcache/` without
            // activating them in unpure / menu sessions (`ET:Legacy 2.77+` container isolation).
            if dir_tier.is_home_dir() {
                let dlcache_path = game_path.join(DLCACHE_DIR);
                if dlcache_path.is_dir() {
                    match fs::read_dir(&dlcache_path) {
                        Ok(entries) => index_paks(
                            entries
                                .flatten()
                                .map(|entry| entry.path())
                                .filter(|path| is_pk3_file(path))
                                .collect(),
                            true,
                        ),
                        Err(err) => tracing::warn!(
                            path = %dlcache_path.display(),
                            error = %err,
                            "skipping unreadable dlcache directory during VFS mount"
                        ),
                    }
                }
            }

            Ok(())
        };

        if has_distinct_mod {
            mount_game_root(
                &config.home_path,
                &game_dir,
                LayerTier::HomeGameDir,
                LayerTier::HomeGamePk3,
            )?;
            mount_game_root(
                &config.base_path,
                &game_dir,
                LayerTier::BaseGameDir,
                LayerTier::BaseGamePk3,
            )?;
        }

        if let Some(base_game) = &base_game {
            mount_game_root(
                &config.home_path,
                base_game,
                LayerTier::HomeBaseGameDir,
                LayerTier::HomeBaseGamePk3,
            )?;
            mount_game_root(
                &config.base_path,
                base_game,
                LayerTier::BaseBaseGameDir,
                LayerTier::BaseBaseGamePk3,
            )?;
        }

        mount_game_root(
            &config.home_path,
            "etmain",
            LayerTier::HomeEtmainDir,
            LayerTier::HomeEtmainPk3,
        )?;
        mount_game_root(
            &config.base_path,
            "etmain",
            LayerTier::BaseEtmainDir,
            LayerTier::BaseEtmainPk3,
        )?;

        if !paths.is_empty() {
            let group: Result<Vec<_>, _> = paths
                .iter()
                .filter(|path| seen_paks.insert(canonical_or_owned(path)))
                .map(|path| {
                    index_pk3(
                        path,
                        "etmain",
                        LayerTier::HomeEtmainPk3,
                        0,
                        false,
                        true,
                        &all_pk3_paths,
                    )
                })
                .collect();
            match group {
                Ok(group) => {
                    for (layer, open_archive) in group {
                        register_pk3_paths(&mut all_pk3_paths, &layer);
                        if let Some(archive) = open_archive {
                            archive_pool.insert_if_room(layer.id, archive);
                        }
                        pk3_pure_checksums.push(layer.info.pure_checksum);
                        pk3_referenced.push(AtomicBool::new(false));
                        pk3_layers.push(Arc::new(layer));
                    }
                }
                Err(err) => tracing::warn!(%err, "skipping unreadable client-managed PK3 group"),
            }
        }

        let fingerprint = disk_pak_fingerprint(&config, paths);
        let client_managed_paks: Arc<[PathBuf]> = Arc::from(paths);

        let mut vfs = Self {
            config,
            dir_layers,
            pk3_layers,
            pk3_pure_checksums,
            pk3_referenced,
            ordered_layers: Vec::new(),
            ordered_dir_ranks: Vec::new(),
            ordered_pk3_ranks: Vec::new(),
            all_pk3_paths: Arc::new(all_pk3_paths),
            archive_pool,
            active_pk3_indices: Vec::new(),
            active_pk3_mask: Vec::new(),
            pk3_index: HashMap::new(),
            pk3_index_dirty: true,
            pure_pk3_indices: Vec::new(),
            pure_pk3_ranks: Vec::new(),
            pure_pk3_mask: Vec::new(),
            pure_all_pk3_indices: Vec::new(),
            pure_pk3_index: HashMap::new(),
            server_referenced_paks: Vec::new(),
            active_map_bsp: None,
            server_scoped: false,
            is_pure: false,
            pure: RwLock::new(PureState::new()),
            disk_pak_fingerprint: fingerprint,
            client_managed_paks,
        };
        vfs.sort_layers();
        Ok(vfs)
    }

    /// Creates a lightweight unscoped view sharing every indexed loose-directory layer, `.pk3`
    /// central-directory index, interned path set, and open-handle pool via `Arc` without opening
    /// any archive or scanning the filesystem (#108).
    ///
    /// The returned [`Vfs`] starts unscoped (`sv_pure 0`, no server/map scope, fresh per-instance
    /// `referenced_paks` and feed-0 `pure_checksum` state) and is ready for
    /// [`Self::set_local_map_scope`], [`Self::set_unpure_server_scope`], or
    /// [`Self::set_pure_server_with_referenced`]. Mutating scope or pure state on the returned
    /// instance never affects `self` or concurrent readers holding an older `Arc<Vfs>`.
    #[must_use]
    pub fn rescoped(&self) -> Self {
        let pk3_pure_checksums = self
            .pk3_layers
            .iter()
            .map(|pk3| pk3.info.pure_checksum)
            .collect();
        let pk3_referenced = (0..self.pk3_layers.len())
            .map(|_| AtomicBool::new(false))
            .collect();
        let mut vfs = Self {
            config: self.config.clone(),
            dir_layers: self.dir_layers.clone(),
            pk3_layers: self.pk3_layers.clone(),
            pk3_pure_checksums,
            pk3_referenced,
            ordered_layers: self.ordered_layers.clone(),
            ordered_dir_ranks: self.ordered_dir_ranks.clone(),
            ordered_pk3_ranks: self.ordered_pk3_ranks.clone(),
            all_pk3_paths: Arc::clone(&self.all_pk3_paths),
            archive_pool: Arc::clone(&self.archive_pool),
            active_pk3_indices: Vec::new(),
            active_pk3_mask: Vec::new(),
            pk3_index: HashMap::new(),
            pk3_index_dirty: true,
            pure_pk3_indices: Vec::new(),
            pure_pk3_ranks: Vec::new(),
            pure_pk3_mask: Vec::new(),
            pure_all_pk3_indices: Vec::new(),
            pure_pk3_index: HashMap::new(),
            server_referenced_paks: Vec::new(),
            active_map_bsp: None,
            server_scoped: false,
            is_pure: false,
            pure: RwLock::new(PureState::new()),
            disk_pak_fingerprint: self.disk_pak_fingerprint,
            client_managed_paks: Arc::clone(&self.client_managed_paks),
        };
        vfs.rebuild_active_pk3_indices();
        vfs
    }

    /// Stable non-zero content signature over the mounted roots, game dirs, `sv_pure` mode, and
    /// active layers (in precedence order) (#108).
    ///
    /// Asset caches key invalidation on this signature instead of `Arc::as_ptr` so
    /// [`Self::rescoped`] map changes that keep the same active layer stack preserve cached
    /// textures, characters, weapons, models, and sounds across map switches while still
    /// invalidating whenever a mod, `sv_pure` manifest, or custom map `.pk3` changes.
    #[must_use]
    pub fn active_layer_signature(&self) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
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
    /// `scripts/*.shader` files (#108).
    ///
    /// Used to cache parsed `ShaderLibrary` instances across map switches and [`Self::rescoped`]
    /// transitions whenever the ordered shader-bearing pak set (and any loose `scripts/*.shader`
    /// files in unpure mode) is unchanged.
    #[must_use]
    pub fn shader_pak_signature(&self) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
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
    /// used instead of re-opening and re-indexing every `.pk3` archive (#108).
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

    /// Hot-mount a `.pk3` archive (e.g. immediately after autodownload) into the VFS.
    ///
    /// Indexes only the archive central directory, computes its id Tech 3 checksums using the
    /// active `checksum_feed`, replaces any previously mounted entry at the same path, and
    /// preserves W:ET layer precedence.
    pub fn mount_pk3(&mut self, path: impl AsRef<Path>) -> Result<PakInfo, VfsError> {
        let path = path.as_ref();
        let (game_dir, tier, quarantined) = self.classify_pk3_path(path);
        let checksum_feed = self
            .pure
            .read()
            .map(|p| p.checksum_feed())
            .unwrap_or_default();

        let (layer, open_archive) = index_pk3(
            path,
            &game_dir,
            tier,
            checksum_feed,
            quarantined,
            false,
            &self.all_pk3_paths,
        )?;
        let info = layer.info.clone();

        let target_canon = canonical_or_owned(path);
        let mut replaced = false;
        let mut next_layers = Vec::with_capacity(self.pk3_layers.len() + 1);
        let mut next_pure_checksums = Vec::with_capacity(self.pk3_pure_checksums.len() + 1);
        let mut next_referenced = Vec::with_capacity(self.pk3_referenced.len() + 1);
        for ((existing, pure_crc), referenced) in self
            .pk3_layers
            .drain(..)
            .zip(self.pk3_pure_checksums.drain(..))
            .zip(self.pk3_referenced.drain(..))
        {
            if canonical_or_owned(&existing.info.path) == target_canon {
                replaced = true;
                self.archive_pool.remove(existing.id);
            } else {
                next_layers.push(existing);
                next_pure_checksums.push(pure_crc);
                next_referenced.push(referenced);
            }
        }
        self.pk3_layers = next_layers;
        self.pk3_pure_checksums = next_pure_checksums;
        self.pk3_referenced = next_referenced;
        if let Some(archive) = open_archive {
            self.archive_pool.insert_if_room(layer.id, archive);
        }
        if !replaced {
            register_pk3_paths(Arc::make_mut(&mut self.all_pk3_paths), &layer);
        }
        self.pk3_pure_checksums.push(layer.info.pure_checksum);
        self.pk3_referenced.push(AtomicBool::new(false));
        self.pk3_layers.push(Arc::new(layer));
        if replaced {
            self.rebuild_all_pk3_paths();
        }
        self.sort_layers();
        self.rebuild_pure_pk3_indices();
        self.evict_inactive_quarantined_handles();
        self.disk_pak_fingerprint = disk_pak_fingerprint(&self.config, &self.client_managed_paks);

        Ok(info)
    }

    fn rebuild_all_pk3_paths(&mut self) {
        let total = self
            .pk3_layers
            .iter()
            .fold(0usize, |acc, pk3| acc.saturating_add(pk3.entries.len()));
        let mut paths = HashSet::with_capacity(total);
        for pk3 in &self.pk3_layers {
            register_pk3_paths(&mut paths, pk3);
        }
        self.all_pk3_paths = Arc::new(paths);
    }

    fn sort_layers(&mut self) {
        self.dir_layers.sort_by_key(|d| d.tier);
        let mut combined: Vec<(Arc<Pk3Layer>, i32, bool)> = self
            .pk3_layers
            .drain(..)
            .zip(self.pk3_pure_checksums.drain(..))
            .zip(self.pk3_referenced.drain(..))
            .map(|((layer, pure_crc), referenced)| (layer, pure_crc, referenced.into_inner()))
            .collect();
        combined.sort_by(|(a, _, _), (b, _, _)| {
            a.tier
                .cmp(&b.tier)
                .then_with(|| b.sort_name.cmp(&a.sort_name))
                .then_with(|| b.info.name.cmp(&a.info.name))
                .then_with(|| a.quarantined.cmp(&b.quarantined))
        });
        for (layer, pure_crc, referenced) in combined {
            self.pk3_layers.push(layer);
            self.pk3_pure_checksums.push(pure_crc);
            self.pk3_referenced.push(AtomicBool::new(referenced));
        }

        let mut layers: Vec<(LayerTier, LayerIndex)> =
            Vec::with_capacity(self.dir_layers.len() + self.pk3_layers.len());
        for (idx, dir) in self.dir_layers.iter().enumerate() {
            layers.push((dir.tier, LayerIndex::Dir(idx)));
        }
        for (idx, pk3) in self.pk3_layers.iter().enumerate() {
            layers.push((pk3.tier, LayerIndex::Pk3(idx)));
        }
        // Stable sort preserves the reverse-lexicographical ordering already established within
        // each PK3 tier.
        layers.sort_by_key(|(tier, _)| *tier);
        self.ordered_layers = layers.into_iter().map(|(_, layer)| layer).collect();

        self.ordered_dir_ranks.clear();
        self.ordered_dir_ranks
            .resize(self.dir_layers.len(), usize::MAX);
        self.ordered_pk3_ranks.clear();
        self.ordered_pk3_ranks
            .resize(self.pk3_layers.len(), usize::MAX);
        for (rank, &layer) in self.ordered_layers.iter().enumerate() {
            match layer {
                LayerIndex::Dir(idx) => self.ordered_dir_ranks[idx] = rank,
                LayerIndex::Pk3(idx) => self.ordered_pk3_ranks[idx] = rank,
            }
        }

        self.pk3_index_dirty = true;
        self.rebuild_active_pk3_indices();
    }

    fn classify_pk3_path(&self, path: &Path) -> (String, LayerTier, bool) {
        let parent = path.parent().map(canonical_or_owned);
        let in_game_dir = |root: &Path, game: &str, dlcache: bool| -> bool {
            if root.as_os_str().is_empty() {
                return false;
            }
            let mut expected = root.join(game);
            if dlcache {
                expected.push(DLCACHE_DIR);
            }
            parent.as_ref() == Some(&canonical_or_owned(&expected))
        };

        let (home, base) = (&self.config.home_path, &self.config.base_path);
        let mut games = Vec::with_capacity(3);
        if !self.config.fs_game.eq_ignore_ascii_case("etmain") {
            games.push((
                self.config.fs_game.as_str(),
                LayerTier::HomeGamePk3,
                LayerTier::BaseGamePk3,
            ));
        }
        if let Some(base_game) = &self.config.fs_basegame {
            games.push((
                base_game.as_str(),
                LayerTier::HomeBaseGamePk3,
                LayerTier::BaseBaseGamePk3,
            ));
        }
        games.push(("etmain", LayerTier::HomeEtmainPk3, LayerTier::BaseEtmainPk3));
        for (game, home_tier, base_tier) in games {
            for (root, tier, dlcache) in [
                (home, home_tier, true),
                (home, home_tier, false),
                (base, base_tier, false),
            ] {
                if in_game_dir(root, game, dlcache) {
                    return (game.to_owned(), tier, dlcache);
                }
            }
        }

        // External / standalone path (e.g. direct hot-mount in tests): infer game_dir from parent
        // (or grandparent when inside `dlcache/`).
        let raw_parent = path.parent();
        let is_dlcache = raw_parent
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case(DLCACHE_DIR));
        let game_parent = if is_dlcache {
            raw_parent.and_then(Path::parent)
        } else {
            raw_parent
        };
        let inferred_game = game_parent
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| self.config.fs_game.clone());

        let tier = if inferred_game.eq_ignore_ascii_case("etmain") {
            LayerTier::HomeEtmainPk3
        } else {
            LayerTier::HomeGamePk3
        };
        (inferred_game, tier, is_dlcache)
    }
}

/// Computes a lightweight metadata fingerprint `(path, byte_len, mtime_nanos)` over all `.pk3`
/// archives visible to `config` (including `<fs_game>`, `<fs_basegame>`, `etmain`, their home
/// `dlcache/` folders, and client-managed `extra_paks`) using only directory listings and `stat`
/// metadata — never opening or parsing any `.pk3` archive (#108).
#[must_use]
pub fn disk_pak_fingerprint(config: &VfsConfig, extra_paks: &[PathBuf]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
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

fn hash_loose_shader_files(
    dir: &DirLayer,
    hasher: &mut std::collections::hash_map::DefaultHasher,
) {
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

fn register_pk3_paths(all_paths: &mut HashSet<Arc<str>>, layer: &Pk3Layer) {
    for path in layer.entries.keys() {
        if !all_paths.contains(path) {
            all_paths.insert(Arc::clone(path));
        }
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

fn sort_pk3_paths_desc(paths: &mut [PathBuf]) {
    paths.sort_by(|a, b| {
        let a_name = a.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let b_name = b.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        cmp_ascii_ci(b_name, a_name).then_with(|| b_name.cmp(a_name))
    });
}

#[cfg(test)]
mod tests;
