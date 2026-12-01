//! Layered `.pk3` and loose-directory virtual filesystem matching W:ET search precedence.

use std::cmp::Ordering as CmpOrdering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::sync::atomic::Ordering;

use crate::checksum::com_block_checksum_key;
use crate::error::VfsError;
use crate::path::{DLCACHE_DIR, normalize_vfs_dir, normalize_vfs_path_cow, validate_game_dir};
use crate::pure::{PakInfo, PureState};

mod loose;
mod pk3;

use loose::{collect_loose_dir_files, resolve_loose_file};
pub use pk3::{MAX_PK3_ENTRY_BYTES, pk3_file_checksum};
use pk3::{Pk3Layer, index_pk3, read_pk3_entry};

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
    /// Lowercase top-level entry name -> on-disk path(s) captured during mount (supporting
    /// multiple case variants on case-sensitive filesystems), used to skip `fs::read_dir`
    /// syscalls on loose-file lookup misses.
    top_level_entries: HashMap<String, Vec<PathBuf>>,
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
    /// Unpacked directory layers sorted by [`LayerTier`].
    dir_layers: Vec<DirLayer>,
    /// Mounted `.pk3` archive layers sorted by `(tier, reverse lexicographical filename)`.
    pk3_layers: Vec<Pk3Layer>,
    /// Precomputed unified precedence order indexing into `dir_layers` and `pk3_layers`.
    ordered_layers: Vec<LayerIndex>,
    /// Precomputed indices into `pk3_layers` that are active in unpure mode (excludes quarantined
    /// `dlcache` archives and unrelated custom map paks when a map/server scope is active).
    active_pk3_indices: Vec<usize>,
    /// Per-layer active mask in unpure mode (parallel to `pk3_layers`).
    active_pk3_mask: Vec<bool>,
    /// Merged overlay index mapping normalized VFS path -> winning `(pk3_idx, zip_index)`
    /// across all currently active unpure `.pk3` archives in precedence order.
    pk3_index: HashMap<String, (usize, usize)>,
    /// Precomputed indices into `pk3_layers` in `sv_paks` server precedence order that are active
    /// for asset reads (excludes unreferenced custom map paks when `sv_referencedPaks` is set).
    pure_pk3_indices: Vec<usize>,
    /// Per-layer active mask in pure mode (parallel to `pk3_layers`).
    pure_pk3_mask: Vec<bool>,
    /// All `sv_paks`-authorized `.pk3` indices (including unreferenced map paks), used so server
    /// map discovery (e.g. Call Vote -> Map) still sees every map hosted by the server.
    pure_all_pk3_indices: Vec<usize>,
    /// Merged overlay index mapping normalized VFS path -> winning `(pk3_idx, zip_index)`
    /// across active `sv_paks`-authorized `.pk3` archives in server precedence order.
    pure_pk3_index: HashMap<String, (usize, usize)>,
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

        let mut dir_layers = Vec::new();
        let mut pk3_layers = Vec::new();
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

            let mut top_level_entries: HashMap<String, Vec<PathBuf>> = HashMap::new();
            let mut pk3_paths = Vec::new();
            for entry in fs::read_dir(&game_path)? {
                let entry = entry?;
                let path = entry.path();
                if let Some(name) = entry.file_name().to_str() {
                    top_level_entries
                        .entry(name.to_ascii_lowercase())
                        .or_default()
                        .push(path.clone());
                }
                if path.is_file()
                    && path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("pk3"))
                {
                    pk3_paths.push(path);
                }
            }

            dir_layers.push(DirLayer {
                tier: dir_tier,
                root: game_path.clone(),
                top_level_entries,
            });

            // Sort in reverse lexicographical order (case-insensitive, matching W:ET Q_stricmp).
            sort_pk3_paths_desc(&mut pk3_paths);

            for pk3_path in pk3_paths {
                let canon_pak = canonical_or_owned(&pk3_path);
                if !seen_paks.insert(canon_pak) {
                    continue;
                }
                match index_pk3(&pk3_path, game_name, pk3_tier, 0, false, false) {
                    Ok(layer) => pk3_layers.push(layer),
                    Err(err) => {
                        tracing::warn!(
                            path = %pk3_path.display(),
                            error = %err,
                            "skipping unreadable PK3 archive during VFS mount"
                        );
                    }
                }
            }

            // Index quarantined autodownloads under `<homepath>/<game>/dlcache/` without
            // activating them in unpure / menu sessions (`ET:Legacy 2.77+` container isolation).
            if dir_tier.is_home_dir() {
                let dlcache_path = game_path.join(DLCACHE_DIR);
                if dlcache_path.is_dir() {
                    let mut dlcache_paks = Vec::new();
                    match fs::read_dir(&dlcache_path) {
                        Ok(entries) => {
                            for entry in entries.flatten() {
                                let path = entry.path();
                                if path.is_file()
                                    && path
                                        .extension()
                                        .and_then(|e| e.to_str())
                                        .is_some_and(|e| e.eq_ignore_ascii_case("pk3"))
                                {
                                    dlcache_paks.push(path);
                                }
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                path = %dlcache_path.display(),
                                error = %err,
                                "skipping unreadable dlcache directory during VFS mount"
                            );
                        }
                    }
                    sort_pk3_paths_desc(&mut dlcache_paks);
                    for pk3_path in dlcache_paks {
                        let canon_pak = canonical_or_owned(&pk3_path);
                        if !seen_paks.insert(canon_pak) {
                            continue;
                        }
                        match index_pk3(&pk3_path, game_name, pk3_tier, 0, true, false) {
                            Ok(layer) => pk3_layers.push(layer),
                            Err(err) => {
                                tracing::warn!(
                                    path = %pk3_path.display(),
                                    error = %err,
                                    "skipping unreadable dlcache PK3 archive during VFS mount"
                                );
                            }
                        }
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
                .map(|path| index_pk3(path, "etmain", LayerTier::HomeEtmainPk3, 0, false, true))
                .collect();
            match group {
                Ok(group) => pk3_layers.extend(group),
                Err(err) => tracing::warn!(%err, "skipping unreadable client-managed PK3 group"),
            }
        }

        let mut vfs = Self {
            config,
            dir_layers,
            pk3_layers,
            ordered_layers: Vec::new(),
            active_pk3_indices: Vec::new(),
            active_pk3_mask: Vec::new(),
            pk3_index: HashMap::new(),
            pure_pk3_indices: Vec::new(),
            pure_pk3_mask: Vec::new(),
            pure_all_pk3_indices: Vec::new(),
            pure_pk3_index: HashMap::new(),
            server_referenced_paks: Vec::new(),
            active_map_bsp: None,
            server_scoped: false,
            is_pure: false,
            pure: RwLock::new(PureState::new()),
        };
        vfs.sort_layers();
        Ok(vfs)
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

        let layer = index_pk3(path, &game_dir, tier, checksum_feed, quarantined, false)?;
        let info = layer.info.clone();

        let target_canon = canonical_or_owned(path);
        self.pk3_layers
            .retain(|existing| canonical_or_owned(&existing.info.path) != target_canon);
        self.pk3_layers.push(layer);
        self.sort_layers();
        self.rebuild_pure_pk3_indices();

        Ok(info)
    }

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
        for pak in &mut self.pk3_layers {
            pak.info.pure_checksum = com_block_checksum_key(&pak.crc_bytes, checksum_feed) as i32;
            *pak.referenced.get_mut() = false;
        }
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
        for pak in &mut self.pk3_layers {
            pak.info.pure_checksum = com_block_checksum_key(&pak.crc_bytes, 0) as i32;
            *pak.referenced.get_mut() = false;
        }
        if let Ok(mut pure) = self.pure.write() {
            pure.clear_pure_server();
        }
        self.is_pure = false;
        self.pure_pk3_indices.clear();
        self.pure_pk3_mask.clear();
        self.pure_all_pk3_indices.clear();
        self.pure_pk3_index.clear();
        self.server_referenced_paks = sv_referenced_paks.to_vec();
        self.active_map_bsp = active_map.and_then(normalize_map_bsp_path);
        self.server_scoped = true;
        self.rebuild_active_pk3_indices();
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
    }

    /// Disable `sv_pure 1` enforcement and clear server/map scoping and tracked referenced paks.
    pub fn clear_pure_server(&mut self) {
        for pak in &mut self.pk3_layers {
            pak.info.pure_checksum = com_block_checksum_key(&pak.crc_bytes, 0) as i32;
            *pak.referenced.get_mut() = false;
        }
        if let Ok(mut pure) = self.pure.write() {
            pure.clear_pure_server();
        }
        self.is_pure = false;
        self.server_scoped = false;
        self.server_referenced_paks.clear();
        self.active_map_bsp = None;
        self.pure_pk3_indices.clear();
        self.pure_pk3_mask.clear();
        self.pure_all_pk3_indices.clear();
        self.pure_pk3_index.clear();
        self.rebuild_active_pk3_indices();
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
        self.pk3_layers.iter().map(|p| p.info.clone()).collect()
    }

    /// Snapshot of all indexed `.pk3` archives in precedence order paired with whether each pak is
    /// currently active under the current `sv_pure`, `dlcache`, and map-scope state.
    #[must_use]
    pub fn pak_statuses(&self) -> Vec<(PakInfo, bool)> {
        self.pk3_layers
            .iter()
            .enumerate()
            .map(|(idx, p)| (p.info.clone(), self.is_layer_active(idx)))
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

    /// Snapshot of the current [`PureState`].
    #[must_use]
    pub fn pure_state(&self) -> PureState {
        self.pure.read().map(|p| p.clone()).unwrap_or_default()
    }

    /// Unkeyed checksums of paks referenced so far.
    #[must_use]
    pub fn referenced_paks(&self) -> Vec<i32> {
        self.pure
            .read()
            .map(|p| p.referenced_paks().to_vec())
            .unwrap_or_default()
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
            .map(|&idx| &self.pk3_layers[idx])
            .find(|pk3| {
                pk3.entries
                    .keys()
                    .any(|k| !k.contains('/') && prefixes.iter().any(|p| k.starts_with(p)))
            })
            .map(|pk3| pk3.info.pure_checksum)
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

    /// Return `(pak_name, checksum)` for any `sv_paks` not currently mounted locally.
    #[must_use]
    pub fn missing_pure_paks(&self) -> Vec<(String, i32)> {
        let paks = self.paks();
        self.pure
            .read()
            .map(|p| p.missing_paks(&paks))
            .unwrap_or_default()
    }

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
    /// When `sv_pure 1` is active, non-pure `.pk3` archives (except client-managed texture packs)
    /// and loose files other than `.cfg` configs are ignored; if the file exists only outside the pure pak list,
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
        let normalized: Vec<(usize, _)> = candidates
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
        String::from_utf8(bytes).map_err(|source| VfsError::InvalidUtf8 {
            path: path.to_owned(),
            source,
        })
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
        String::from_utf8(bytes).map_err(|source| VfsError::InvalidUtf8 {
            path: path.to_owned(),
            source,
        })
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
        let normalized: Vec<(usize, _)> = candidates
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

    /// Returns `true` if `path` exists in any base `etmain` layer (excluding game mods and
    /// non-stock third-party `.pk3` archives).
    #[must_use]
    pub fn base_exists(&self, path: &str) -> bool {
        let Ok(normalized) = normalize_vfs_path_cow(path) else {
            return false;
        };
        let key: &str = &normalized;

        for &layer in &self.ordered_layers {
            match layer {
                LayerIndex::Dir(idx) => {
                    let dir = &self.dir_layers[idx];
                    if !self.is_pure
                        && dir.tier.is_etmain()
                        && resolve_loose_file(dir, key).is_some()
                    {
                        return true;
                    }
                }
                LayerIndex::Pk3(idx) => {
                    let pk3 = &self.pk3_layers[idx];
                    if pk3.is_base_game_layer() && pk3.entries.contains_key(key) {
                        return true;
                    }
                }
            }
        }
        false
    }

    /// List deduplicated, sorted normalized VFS file paths directly inside `dir` from base
    /// `etmain` layers only (excluding game mods and non-stock third-party `.pk3` archives).
    pub fn list_base_files(&self, dir: &str, ext: Option<&str>) -> Result<Vec<String>, VfsError> {
        let norm_dir = normalize_vfs_dir(dir)?;
        let norm_ext = normalize_extension(ext);
        let mut results = BTreeSet::new();

        if !self.is_pure {
            for dir_layer in &self.dir_layers {
                if !dir_layer.tier.is_etmain() {
                    continue;
                }
                collect_loose_dir_files(
                    &dir_layer.root,
                    &norm_dir,
                    norm_ext.as_deref(),
                    false,
                    &mut results,
                )?;
            }
        }

        for pk3 in &self.pk3_layers {
            if !pk3.is_base_game_layer() {
                continue;
            }
            for entry_path in pk3.entries.keys() {
                if matches_dir_and_ext(entry_path, &norm_dir, norm_ext.as_deref(), false) {
                    results.insert(entry_path.clone());
                }
            }
        }

        Ok(results.into_iter().collect())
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

    /// List deduplicated, sorted normalized VFS file paths directly inside `dir`.
    ///
    /// - `dir` may be `""` for the VFS root, or a relative directory such as `"maps"` or
    ///   `"scripts/"`.
    /// - `ext` optionally filters by case-insensitive file extension (accepting either `".bsp"`
    ///   or `"bsp"`, or `None` / `Some("")` for all files).
    /// - Respects `sv_pure 1`, `dlcache` quarantine, and active map-pak scoping.
    pub fn list_files(&self, dir: &str, ext: Option<&str>) -> Result<Vec<String>, VfsError> {
        self.list_files_inner(dir, ext, false)
    }

    /// Recursively list deduplicated, sorted normalized VFS file paths beneath `dir`.
    pub fn list_files_recursive(
        &self,
        dir: &str,
        ext: Option<&str>,
    ) -> Result<Vec<String>, VfsError> {
        self.list_files_inner(dir, ext, true)
    }

    /// List deduplicated, sorted `"maps/<name>.bsp"` paths available for map pickers, `/map`
    /// completion, and Call Vote -> Map menus.
    ///
    /// Unlike [`Self::list_files`], this intentionally looks past per-map asset scoping and
    /// `dlcache` quarantine:
    /// - When `sv_pure 1` is active, it scans every `sv_paks`-authorized pak present on disk
    ///   (so players can still vote for other maps hosted on the server).
    /// - When unpure, it scans all loose directories and all indexed `.pk3` archives (including
    ///   `dlcache` and currently excluded custom map paks), so Map Explorer and `/map` can launch
    ///   any installed or downloaded map without letting those paks bleed assets into other maps.
    pub fn list_discoverable_maps(&self) -> Result<Vec<String>, VfsError> {
        let mut results = BTreeSet::new();
        if self.is_pure {
            for &idx in &self.pure_all_pk3_indices {
                let pk3 = &self.pk3_layers[idx];
                for entry_path in pk3.entries.keys() {
                    if matches_dir_and_ext(entry_path, "maps", Some(".bsp"), false) {
                        results.insert(entry_path.clone());
                    }
                }
            }
            return Ok(results.into_iter().collect());
        }

        for dir_layer in &self.dir_layers {
            collect_loose_dir_files(&dir_layer.root, "maps", Some(".bsp"), false, &mut results)?;
        }
        for pk3 in &self.pk3_layers {
            for entry_path in pk3.entries.keys() {
                if matches_dir_and_ext(entry_path, "maps", Some(".bsp"), false) {
                    results.insert(entry_path.clone());
                }
            }
        }
        Ok(results.into_iter().collect())
    }

    /// List normalized file paths directly inside `dir` in W:ET search-path priority order
    /// (ET `FS_ListFilteredFiles`): highest-precedence layer first, loose files in sorted order,
    /// `.pk3` entries in archive (central directory) order; each path is listed once, at its
    /// highest-precedence layer. Honours `sv_pure 1`, `dlcache` quarantine, and map-pak scoping.
    pub fn list_files_in_search_order(
        &self,
        dir: &str,
        ext: Option<&str>,
    ) -> Result<Vec<String>, VfsError> {
        let norm_dir = normalize_vfs_dir(dir)?;
        let norm_ext = normalize_extension(ext);
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        if self.is_pure {
            for &idx in &self.pure_pk3_indices {
                let mut entries: Vec<(&String, usize)> = self.pk3_layers[idx]
                    .entries
                    .iter()
                    .filter(|(path, _)| {
                        matches_dir_and_ext(path, &norm_dir, norm_ext.as_deref(), false)
                    })
                    .map(|(path, &zip_index)| (path, zip_index))
                    .collect();
                entries.sort_by_key(|&(_, zip_index)| zip_index);
                for (path, _) in entries {
                    if seen.insert(path.clone()) {
                        out.push(path.clone());
                    }
                }
            }
            return Ok(out);
        }

        for &layer in &self.ordered_layers {
            match layer {
                LayerIndex::Dir(idx) => {
                    let mut files = BTreeSet::new();
                    collect_loose_dir_files(
                        &self.dir_layers[idx].root,
                        &norm_dir,
                        norm_ext.as_deref(),
                        false,
                        &mut files,
                    )?;
                    for path in files {
                        if seen.insert(path.clone()) {
                            out.push(path);
                        }
                    }
                }
                LayerIndex::Pk3(idx) => {
                    if !self.active_pk3_mask.get(idx).copied().unwrap_or(false) {
                        continue;
                    }
                    let mut entries: Vec<(&String, usize)> = self.pk3_layers[idx]
                        .entries
                        .iter()
                        .filter(|(path, _)| {
                            matches_dir_and_ext(path, &norm_dir, norm_ext.as_deref(), false)
                        })
                        .map(|(path, &zip_index)| (path, zip_index))
                        .collect();
                    entries.sort_by_key(|&(_, zip_index)| zip_index);
                    for (path, _) in entries {
                        if seen.insert(path.clone()) {
                            out.push(path.clone());
                        }
                    }
                }
            }
        }
        Ok(out)
    }

    fn list_files_inner(
        &self,
        dir: &str,
        ext: Option<&str>,
        recursive: bool,
    ) -> Result<Vec<String>, VfsError> {
        let norm_dir = normalize_vfs_dir(dir)?;
        let norm_ext = normalize_extension(ext);
        let mut results = BTreeSet::new();

        if self.is_pure {
            for &idx in &self.pure_pk3_indices {
                let pk3 = &self.pk3_layers[idx];
                for entry_path in pk3.entries.keys() {
                    if matches_dir_and_ext(entry_path, &norm_dir, norm_ext.as_deref(), recursive) {
                        results.insert(entry_path.clone());
                    }
                }
            }
            return Ok(results.into_iter().collect());
        }

        for dir_layer in &self.dir_layers {
            collect_loose_dir_files(
                &dir_layer.root,
                &norm_dir,
                norm_ext.as_deref(),
                recursive,
                &mut results,
            )?;
        }

        for &idx in &self.active_pk3_indices {
            let pk3 = &self.pk3_layers[idx];
            for entry_path in pk3.entries.keys() {
                if matches_dir_and_ext(entry_path, &norm_dir, norm_ext.as_deref(), recursive) {
                    results.insert(entry_path.clone());
                }
            }
        }

        Ok(results.into_iter().collect())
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

    fn sort_layers(&mut self) {
        self.dir_layers.sort_by_key(|d| d.tier);
        self.pk3_layers.sort_by(|a, b| {
            a.tier
                .cmp(&b.tier)
                .then_with(|| b.sort_name.cmp(&a.sort_name))
                .then_with(|| b.info.name.cmp(&a.info.name))
                .then_with(|| a.quarantined.cmp(&b.quarantined))
        });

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
        self.rebuild_active_pk3_indices();
    }

    fn compute_unpure_active_mask(
        &self,
        referenced_paks: &[i32],
        active_map_bsp: Option<&str>,
    ) -> Vec<bool> {
        let map_scoping = active_map_bsp.is_some() || !referenced_paks.is_empty();
        let regular_has_map = active_map_bsp.is_some_and(|bsp| {
            self.dir_layers
                .iter()
                .any(|dir| resolve_loose_file(dir, bsp).is_some())
                || self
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
                } else if !regular_has_map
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
                    || active_map_bsp.is_some_and(|bsp| pk3.has_map(bsp))
            } else {
                true
            };
            mask.push(active);
        }
        mask
    }

    fn rebuild_active_pk3_indices(&mut self) {
        self.active_pk3_mask = self.compute_unpure_active_mask(
            &self.server_referenced_paks,
            self.active_map_bsp.as_deref(),
        );
        self.active_pk3_indices.clear();
        for (idx, &active) in self.active_pk3_mask.iter().enumerate() {
            if active {
                self.active_pk3_indices.push(idx);
            }
        }
        self.pk3_index.clear();
        let max_entries = self
            .active_pk3_indices
            .iter()
            .map(|&idx| self.pk3_layers[idx].entries.len())
            .max()
            .unwrap_or(0);
        self.pk3_index.reserve(max_entries);
        for &pk3_idx in &self.active_pk3_indices {
            for (path, &zip_index) in &self.pk3_layers[pk3_idx].entries {
                if !self.pk3_index.contains_key(path) {
                    self.pk3_index.insert(path.clone(), (pk3_idx, zip_index));
                }
            }
        }
    }

    fn rebuild_pure_pk3_indices(&mut self) {
        self.pure_pk3_indices.clear();
        self.pure_all_pk3_indices.clear();
        self.pure_pk3_mask.clear();
        self.pure_pk3_index.clear();
        if !self.is_pure {
            return;
        }
        let Ok(pure) = self.pure.read() else {
            return;
        };
        let sv_referenced = pure.sv_referenced_paks();
        let filter_map_paks = !sv_referenced.is_empty() || self.active_map_bsp.is_some();
        self.pure_pk3_mask.resize(self.pk3_layers.len(), false);

        for &pak_checksum in pure.sv_paks() {
            for (idx, pk3) in self.pk3_layers.iter().enumerate() {
                if pk3.info.checksum != pak_checksum || self.pure_all_pk3_indices.contains(&idx) {
                    continue;
                }
                self.pure_all_pk3_indices.push(idx);
                let excluded_map_pak = filter_map_paks
                    && pk3.is_custom_map_pak
                    && !sv_referenced.contains(&pak_checksum)
                    && !self
                        .active_map_bsp
                        .as_deref()
                        .is_some_and(|bsp| pk3.has_map(bsp));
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
        }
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
        self.pure_pk3_indices.splice(overlay_at..overlay_at, overlays);
        let max_entries = self
            .pure_pk3_indices
            .iter()
            .map(|&idx| self.pk3_layers[idx].entries.len())
            .max()
            .unwrap_or(0);
        self.pure_pk3_index.reserve(max_entries);
        for &pk3_idx in &self.pure_pk3_indices {
            for (path, &zip_index) in &self.pk3_layers[pk3_idx].entries {
                if !self.pure_pk3_index.contains_key(path) {
                    self.pure_pk3_index
                        .insert(path.clone(), (pk3_idx, zip_index));
                }
            }
        }
    }

    fn classify_pk3_path(&self, path: &Path) -> (String, LayerTier, bool) {
        let parent = path.parent().map(canonical_or_owned);
        let has_distinct_mod = !self.config.fs_game.eq_ignore_ascii_case("etmain");

        let matches_dir = |base: &Path, sub: &str| -> bool {
            if base.as_os_str().is_empty() {
                return false;
            }
            let expected = canonical_or_owned(&base.join(sub));
            parent.as_ref().is_some_and(|p| p == &expected)
        };
        let matches_dlcache = |base: &Path, sub: &str| -> bool {
            if base.as_os_str().is_empty() {
                return false;
            }
            let expected = canonical_or_owned(&base.join(sub).join(DLCACHE_DIR));
            parent.as_ref().is_some_and(|p| p == &expected)
        };

        if has_distinct_mod {
            if matches_dlcache(&self.config.home_path, &self.config.fs_game) {
                return (self.config.fs_game.clone(), LayerTier::HomeGamePk3, true);
            }
            if matches_dir(&self.config.home_path, &self.config.fs_game) {
                return (self.config.fs_game.clone(), LayerTier::HomeGamePk3, false);
            }
            if matches_dir(&self.config.base_path, &self.config.fs_game) {
                return (self.config.fs_game.clone(), LayerTier::BaseGamePk3, false);
            }
        }

        if let Some(base_game) = &self.config.fs_basegame {
            if matches_dlcache(&self.config.home_path, base_game) {
                return (base_game.clone(), LayerTier::HomeBaseGamePk3, true);
            }
            if matches_dir(&self.config.home_path, base_game) {
                return (base_game.clone(), LayerTier::HomeBaseGamePk3, false);
            }
            if matches_dir(&self.config.base_path, base_game) {
                return (base_game.clone(), LayerTier::BaseBaseGamePk3, false);
            }
        }

        if matches_dlcache(&self.config.home_path, "etmain") {
            return ("etmain".to_owned(), LayerTier::HomeEtmainPk3, true);
        }
        if matches_dir(&self.config.home_path, "etmain") {
            return ("etmain".to_owned(), LayerTier::HomeEtmainPk3, false);
        }
        if matches_dir(&self.config.base_path, "etmain") {
            return ("etmain".to_owned(), LayerTier::BaseEtmainPk3, false);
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

/// Normalizes a map identifier (`"radar"`, `"maps/radar.bsp"`, `"MAPS\\Radar"`) into a canonical
/// lowercase `"maps/<stem>.bsp"` VFS path, rejecting empty or traversal names.
fn normalize_map_bsp_path(map_name: &str) -> Option<String> {
    let trimmed = map_name.trim().replace('\\', "/");
    let lower = trimmed.to_ascii_lowercase();
    let stripped = lower.strip_prefix("maps/").unwrap_or(&lower);
    let stem = stripped.strip_suffix(".bsp").unwrap_or(stripped);
    if stem.is_empty() || stem.contains('/') || stem.contains("..") || stem.contains('\0') {
        return None;
    }
    Some(format!("maps/{stem}.bsp"))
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
fn read_references_pak(normalized: &str) -> bool {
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

fn normalize_extension(ext: Option<&str>) -> Option<String> {
    let ext = ext?.trim();
    if ext.is_empty() {
        return None;
    }
    let lowered = ext.to_ascii_lowercase();
    if lowered.starts_with('.') {
        Some(lowered)
    } else {
        Some(format!(".{lowered}"))
    }
}

fn matches_dir_and_ext(
    normalized_path: &str,
    norm_dir: &str,
    norm_ext: Option<&str>,
    recursive: bool,
) -> bool {
    let remainder = if norm_dir.is_empty() {
        normalized_path
    } else {
        let Some(rest) = normalized_path.strip_prefix(norm_dir) else {
            return false;
        };
        let Some(rest) = rest.strip_prefix('/') else {
            return false;
        };
        rest
    };

    if remainder.is_empty() {
        return false;
    }
    if !recursive && remainder.contains('/') {
        return false;
    }
    if let Some(ext) = norm_ext
        && !normalized_path.ends_with(ext)
    {
        return false;
    }
    true
}

#[cfg(test)]
mod tests;
