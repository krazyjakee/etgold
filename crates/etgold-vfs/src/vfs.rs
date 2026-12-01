//! Layered `.pk3` and loose-directory virtual filesystem matching W:ET search precedence.

use std::cmp::Ordering as CmpOrdering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::RwLock;

use crate::error::VfsError;
use crate::path::{DLCACHE_DIR, validate_game_dir};
use crate::pure::{PakInfo, PureState};

mod list;
mod loose;
mod pk3;
mod read;
mod scope;

pub use pk3::{MAX_PK3_ENTRY_BYTES, pk3_file_checksum};
use pk3::{Pk3Layer, index_pk3};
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
                if is_pk3_file(&path) {
                    pk3_paths.push(path);
                }
            }

            dir_layers.push(DirLayer {
                tier: dir_tier,
                root: game_path.clone(),
                top_level_entries,
            });

            let mut index_paks = |mut paths: Vec<PathBuf>, quarantined: bool| {
                // Reverse lexicographical order (case-insensitive, matching W:ET Q_stricmp).
                sort_pk3_paths_desc(&mut paths);
                for pk3_path in paths {
                    if !seen_paks.insert(canonical_or_owned(&pk3_path)) {
                        continue;
                    }
                    match index_pk3(&pk3_path, game_name, pk3_tier, 0, quarantined, false) {
                        Ok(layer) => pk3_layers.push(layer),
                        Err(err) => tracing::warn!(
                            path = %pk3_path.display(),
                            error = %err,
                            quarantined,
                            "skipping unreadable PK3 archive during VFS mount"
                        ),
                    }
                }
            };
            index_paks(pk3_paths, false);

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

fn is_pk3_file(path: &Path) -> bool {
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
