//! Layered `.pk3` and loose-directory virtual filesystem matching W:ET search precedence.

use std::cmp::Ordering as CmpOrdering;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, RwLock};

use zip::ZipArchive;

use crate::checksum::{
    com_block_checksum, com_block_checksum_key, compute_pak_checksums_from_bytes,
};
use crate::error::VfsError;
use crate::path::{
    normalize_vfs_dir, normalize_vfs_path, normalize_vfs_path_cow, validate_game_dir,
};
use crate::pure::{PakInfo, PureState};

/// Maximum decompressed size of a single `.pk3` entry (256 MiB).
///
/// Archives may come from untrusted autodownloads, so both the declared central-directory size
/// and the actual decompressed stream are bounded to defuse forged sizes and ZIP bombs.
pub const MAX_PK3_ENTRY_BYTES: u64 = 256 * 1024 * 1024;

/// Initial buffer reservation cap for a `.pk3` entry read; larger entries grow on demand.
const PK3_ENTRY_INITIAL_CAPACITY: u64 = 1024 * 1024;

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

#[derive(Debug, Clone)]
struct Pk3EntryMeta {
    zip_index: usize,
}

struct Pk3Layer {
    tier: LayerTier,
    sort_name: String,
    info: PakInfo,
    /// Contiguous little-endian CRC32 bytes of all non-empty file entries in archive order.
    crc_bytes: Vec<u8>,
    /// Case-insensitive normalized VFS path -> archive entry index.
    entries: HashMap<String, Pk3EntryMeta>,
    /// Open archive handle for lazy on-demand decompression.
    archive: Mutex<ZipArchive<BufReader<File>>>,
    /// Tracks whether this pak has already been recorded in `PureState::referenced_paks`.
    referenced: AtomicBool,
}

impl std::fmt::Debug for Pk3Layer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Pk3Layer")
            .field("tier", &self.tier)
            .field("info", &self.info)
            .field("indexed_entries", &self.entries.len())
            .finish()
    }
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
    /// Merged overlay index mapping normalized VFS path -> winning `(pk3_idx, zip_index)`
    /// across all mounted `.pk3` archives in precedence order.
    pk3_index: HashMap<String, (usize, usize)>,
    /// Precomputed indices into `pk3_layers` in `sv_paks` server precedence order.
    pure_pk3_indices: Vec<usize>,
    /// Merged overlay index mapping normalized VFS path -> winning `(pk3_idx, zip_index)`
    /// across `sv_paks`-authorized `.pk3` archives in server precedence order.
    pure_pk3_index: HashMap<String, (usize, usize)>,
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

    /// Mounts a client-managed PK3 group at the home `etmain` tier, using the archive names and
    /// checksums for normal precedence and pure-server filtering. Skips the group if it cannot
    /// be indexed in full.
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

        // Helper closure to mount a game directory (loose dir + its *.pk3 archives).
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
                match index_pk3(&pk3_path, game_name, pk3_tier, 0) {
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
                .map(|path| index_pk3(path, "etmain", LayerTier::HomeEtmainPk3, 0))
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
            pk3_index: HashMap::new(),
            pure_pk3_indices: Vec::new(),
            pure_pk3_index: HashMap::new(),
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
        let (game_dir, tier) = self.classify_pk3_path(path);
        let checksum_feed = self
            .pure
            .read()
            .map(|p| p.checksum_feed())
            .unwrap_or_default();

        let layer = index_pk3(path, &game_dir, tier, checksum_feed)?;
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
        for pak in &mut self.pk3_layers {
            pak.info.pure_checksum = com_block_checksum_key(&pak.crc_bytes, checksum_feed) as i32;
            *pak.referenced.get_mut() = false;
        }
        if let Ok(mut pure) = self.pure.write() {
            pure.set_pure_server(checksum_feed, sv_paks, sv_pak_names);
        }
        self.is_pure = !sv_paks.is_empty();
        self.rebuild_pure_pk3_indices();
    }

    /// Disable `sv_pure 1` enforcement and clear tracked referenced paks.
    pub fn clear_pure_server(&mut self) {
        for pak in &mut self.pk3_layers {
            pak.info.pure_checksum = com_block_checksum_key(&pak.crc_bytes, 0) as i32;
            *pak.referenced.get_mut() = false;
        }
        if let Ok(mut pure) = self.pure.write() {
            pure.clear_pure_server();
        }
        self.is_pure = false;
        self.pure_pk3_indices.clear();
        self.pure_pk3_index.clear();
    }

    /// Returns `true` if `sv_pure 1` enforcement is currently active.
    #[must_use]
    pub fn is_pure(&self) -> bool {
        self.is_pure
    }

    /// Snapshot of all mounted `.pk3` archives in precedence order.
    #[must_use]
    pub fn paks(&self) -> Vec<PakInfo> {
        self.pk3_layers.iter().map(|p| p.info.clone()).collect()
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
    /// When `sv_pure 1` is active, non-pure `.pk3` archives and loose files other than `.cfg`
    /// configs are ignored; if the file exists only outside the pure pak list,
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

    #[inline]
    fn record_pk3_referenced(&self, pk3: &Pk3Layer, normalized: &str) {
        if read_references_pak(normalized)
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

    /// Returns `true` if `path` exists in any active layer (respecting `sv_pure 1`).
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

        self.exists_in_any_unfiltered_layer(key)
    }

    /// List deduplicated, sorted normalized VFS file paths directly inside `dir`.
    ///
    /// - `dir` may be `""` for the VFS root, or a relative directory such as `"maps"` or
    ///   `"scripts/"`.
    /// - `ext` optionally filters by case-insensitive file extension (accepting either `".bsp"`
    ///   or `"bsp"`, or `None` / `Some("")` for all files).
    /// - When `sv_pure 1` is active, only entries from authorized pure `.pk3` archives are
    ///   included.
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

    /// List normalized file paths directly inside `dir` in W:ET search-path priority order
    /// (ET `FS_ListFilteredFiles`): highest-precedence layer first, loose files in sorted order,
    /// `.pk3` entries in archive (central directory) order; each path is listed once, at its
    /// highest-precedence layer. Honours `sv_pure 1` like [`Self::list_files`] (pure paks only,
    /// in search order).
    pub fn list_files_in_search_order(
        &self,
        dir: &str,
        ext: Option<&str>,
    ) -> Result<Vec<String>, VfsError> {
        let norm_dir = normalize_vfs_dir(dir)?;
        let norm_ext = normalize_extension(ext);
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for &layer in &self.ordered_layers {
            match layer {
                LayerIndex::Dir(idx) => {
                    if self.is_pure {
                        continue;
                    }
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
                    if self.is_pure && !self.pure_pk3_indices.contains(&idx) {
                        continue;
                    }
                    let mut entries: Vec<(&String, usize)> = self.pk3_layers[idx]
                        .entries
                        .iter()
                        .filter(|(path, _)| {
                            matches_dir_and_ext(path, &norm_dir, norm_ext.as_deref(), false)
                        })
                        .map(|(path, meta)| (path, meta.zip_index))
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

        for pk3 in &self.pk3_layers {
            for entry_path in pk3.entries.keys() {
                if matches_dir_and_ext(entry_path, &norm_dir, norm_ext.as_deref(), recursive) {
                    results.insert(entry_path.clone());
                }
            }
        }

        Ok(results.into_iter().collect())
    }

    fn exists_in_any_unfiltered_layer(&self, normalized: &str) -> bool {
        self.pk3_index.contains_key(normalized)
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
        self.rebuild_pk3_index();
    }

    fn rebuild_pk3_index(&mut self) {
        self.pk3_index.clear();
        let max_entries = self
            .pk3_layers
            .iter()
            .map(|p| p.entries.len())
            .max()
            .unwrap_or(0);
        self.pk3_index.reserve(max_entries);
        for (pk3_idx, pk3) in self.pk3_layers.iter().enumerate() {
            for (path, meta) in &pk3.entries {
                if !self.pk3_index.contains_key(path) {
                    self.pk3_index
                        .insert(path.clone(), (pk3_idx, meta.zip_index));
                }
            }
        }
    }

    fn rebuild_pure_pk3_indices(&mut self) {
        self.pure_pk3_indices.clear();
        self.pure_pk3_index.clear();
        if !self.is_pure {
            return;
        }
        let Ok(pure) = self.pure.read() else {
            return;
        };
        for &pak_checksum in pure.sv_paks() {
            for (idx, pk3) in self.pk3_layers.iter().enumerate() {
                if pk3.info.checksum == pak_checksum && !self.pure_pk3_indices.contains(&idx) {
                    self.pure_pk3_indices.push(idx);
                }
            }
        }
        let max_entries = self
            .pure_pk3_indices
            .iter()
            .map(|&idx| self.pk3_layers[idx].entries.len())
            .max()
            .unwrap_or(0);
        self.pure_pk3_index.reserve(max_entries);
        for &pk3_idx in &self.pure_pk3_indices {
            for (path, meta) in &self.pk3_layers[pk3_idx].entries {
                if !self.pure_pk3_index.contains_key(path) {
                    self.pure_pk3_index
                        .insert(path.clone(), (pk3_idx, meta.zip_index));
                }
            }
        }
    }

    fn classify_pk3_path(&self, path: &Path) -> (String, LayerTier) {
        let parent = path.parent().map(canonical_or_owned);
        let has_distinct_mod = !self.config.fs_game.eq_ignore_ascii_case("etmain");

        let matches_dir = |base: &Path, sub: &str| -> bool {
            if base.as_os_str().is_empty() {
                return false;
            }
            let expected = canonical_or_owned(&base.join(sub));
            parent.as_ref().is_some_and(|p| p == &expected)
        };

        if has_distinct_mod {
            if matches_dir(&self.config.home_path, &self.config.fs_game) {
                return (self.config.fs_game.clone(), LayerTier::HomeGamePk3);
            }
            if matches_dir(&self.config.base_path, &self.config.fs_game) {
                return (self.config.fs_game.clone(), LayerTier::BaseGamePk3);
            }
        }

        if let Some(base_game) = &self.config.fs_basegame {
            if matches_dir(&self.config.home_path, base_game) {
                return (base_game.clone(), LayerTier::HomeBaseGamePk3);
            }
            if matches_dir(&self.config.base_path, base_game) {
                return (base_game.clone(), LayerTier::BaseBaseGamePk3);
            }
        }

        if matches_dir(&self.config.home_path, "etmain") {
            return ("etmain".to_owned(), LayerTier::HomeEtmainPk3);
        }
        if matches_dir(&self.config.base_path, "etmain") {
            return ("etmain".to_owned(), LayerTier::BaseEtmainPk3);
        }

        // External / standalone path (e.g. direct hot-mount in tests): infer game_dir from parent.
        let inferred_game = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| self.config.fs_game.clone());

        let tier = if inferred_game.eq_ignore_ascii_case("etmain") {
            LayerTier::HomeEtmainPk3
        } else {
            LayerTier::HomeGamePk3
        };
        (inferred_game, tier)
    }
}

fn index_pk3(
    path: &Path,
    game_dir: &str,
    tier: LayerTier,
    checksum_feed: u32,
) -> Result<Pk3Layer, VfsError> {
    let file = File::open(path)?;
    let archive = ZipArchive::new(BufReader::new(file)).map_err(|source| VfsError::Zip {
        path: path.to_path_buf(),
        source,
    })?;

    let has_duplicate_names = archive.has_duplicate_names();
    let mut crc_bytes = if has_duplicate_names {
        let mut cd_reader = BufReader::new(File::open(path)?);
        collect_central_dir_crc_bytes(&mut cd_reader, archive.central_directory_start())?
    } else {
        Vec::with_capacity(archive.len() * 4)
    };
    let mut entries = HashMap::with_capacity(archive.len());
    let mut entry_count = 0usize;

    for i in 0..archive.len() {
        let entry = archive.by_index_data(i).map_err(|source| VfsError::Zip {
            path: path.to_path_buf(),
            source,
        })?;
        if entry.is_dir() {
            continue;
        }

        // `FS_LoadZipFile`: only entries with data contribute to `fs_headerLongs`.
        // When the archive has duplicate entry names, `crc_bytes` was already collected
        // directly from the raw central directory so duplicate entries are not collapsed.
        if !has_duplicate_names && counts_toward_checksum(entry.is_dir(), entry.size()) {
            crc_bytes.extend_from_slice(&entry.crc32().to_le_bytes());
        }
        entry_count += 1;

        let raw_name = match entry.name() {
            Ok(name) => name,
            Err(err) => {
                tracing::warn!(
                    archive = %path.display(),
                    index = i,
                    error = %err,
                    "skipping PK3 entry with undecodable filename"
                );
                continue;
            }
        };

        match normalize_vfs_path(&raw_name) {
            Ok(normalized) => {
                entries.insert(normalized, Pk3EntryMeta { zip_index: i });
            }
            Err(err) => {
                tracing::warn!(
                    archive = %path.display(),
                    entry = %raw_name,
                    error = %err,
                    "skipping unsafe PK3 entry path"
                );
            }
        }
    }

    let (checksum, pure_checksum) = compute_pak_checksums_from_bytes(&crc_bytes, checksum_feed);

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_owned();
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&file_name)
        .to_owned();

    Ok(Pk3Layer {
        tier,
        sort_name: file_name.to_ascii_lowercase(),
        info: PakInfo {
            name: stem,
            game_dir: game_dir.to_owned(),
            path: path.to_path_buf(),
            checksum,
            pure_checksum,
            entry_count,
        },
        crc_bytes,
        entries,
        archive: Mutex::new(archive),
        referenced: AtomicBool::new(false),
    })
}

fn read_pk3_entry(pk3: &Pk3Layer, zip_index: usize) -> Result<Vec<u8>, VfsError> {
    let mut archive = pk3
        .archive
        .lock()
        .map_err(|_| VfsError::DownloadProtocol("PK3 archive lock poisoned".into()))?;
    let mut file = archive
        .by_index(zip_index)
        .map_err(|source| VfsError::Zip {
            path: pk3.info.path.clone(),
            source,
        })?;
    let declared = file.size();
    read_bounded(&mut file, declared, MAX_PK3_ENTRY_BYTES, || {
        format!("{}#{zip_index}", pk3.info.path.display())
    })
}

/// Reads an archive entry stream of `declared` bytes, refusing more than `limit` bytes.
///
/// The declared (central-directory) size is never trusted for the allocation, and decompression
/// stops one byte past the limit, which defuses forged sizes and deflate bombs alike.
fn read_bounded<R: Read>(
    reader: R,
    declared: u64,
    limit: u64,
    describe: impl Fn() -> String,
) -> Result<Vec<u8>, VfsError> {
    let too_large = |size: u64| VfsError::EntryTooLarge {
        path: describe(),
        size,
        limit,
    };
    if declared > limit {
        return Err(too_large(declared));
    }
    let capacity = usize::try_from(declared.min(PK3_ENTRY_INITIAL_CAPACITY)).unwrap_or(0);
    let mut buf = Vec::with_capacity(capacity);
    reader.take(limit.saturating_add(1)).read_to_end(&mut buf)?;
    if buf.len() as u64 > limit {
        return Err(too_large(buf.len() as u64));
    }
    Ok(buf)
}

/// File extensions whose reads never mark a pak as referenced.
///
/// ET:Legacy `FS_FOpenFileReadDir` blacklist: these are loaded from every pk3 (`.campaign` only
/// counts while the client itself runs the campaign gametype, which a remote client never does).
const NON_REFERENCING_EXTENSIONS: [&str; 8] = [
    ".shader",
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

/// `FS_LoadZipFile` adds an entry's CRC32 to `fs_headerLongs` only when it has data
/// (`uncompressed_size > 0`); directories and 0-byte files are excluded.
#[inline]
fn counts_toward_checksum(is_dir: bool, uncompressed_size: u64) -> bool {
    !is_dir && uncompressed_size > 0
}

/// Central Directory File Header signature (`PK\x01\x02`, APPNOTE §4.3.12).
const ZIP_CDFH_SIGNATURE: [u8; 4] = [0x50, 0x4b, 0x01, 0x02];

/// Collects little-endian CRC32 bytes in raw central-directory order starting at `cd_start`.
///
/// `zip::ZipArchive` keys entries in an `IndexMap` by raw filename, which collapses duplicate
/// central-directory entries (present in official archives such as ET:Legacy `legacy_v2.86.2.pk3`,
/// which lists `ui/version_generated.h` twice). id Tech 3's `FS_LoadZipFile` walks every raw
/// central-directory record via minizip (`unzGoToFirstFile` / `unzGoToNextFile`), so duplicate
/// entries must remain in `fs_headerLongs` for `sv_referencedPaks` / `sv_paks` checksums to match.
fn collect_central_dir_crc_bytes<R: Read + Seek>(
    reader: &mut R,
    cd_start: u64,
) -> Result<Vec<u8>, VfsError> {
    reader.seek(SeekFrom::Start(cd_start))?;
    let mut crc_bytes = Vec::new();
    let mut sig = [0u8; 4];
    let mut fixed = [0u8; 42];
    let mut scratch = Vec::new();

    loop {
        match reader.read_exact(&mut sig) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(err) => return Err(err.into()),
        }
        if sig != ZIP_CDFH_SIGNATURE {
            break;
        }
        reader.read_exact(&mut fixed)?;

        let crc32 = u32::from_le_bytes([fixed[12], fixed[13], fixed[14], fixed[15]]);
        let uncompressed_32 = u32::from_le_bytes([fixed[20], fixed[21], fixed[22], fixed[23]]);
        let name_len = usize::from(u16::from_le_bytes([fixed[24], fixed[25]]));
        let extra_len = usize::from(u16::from_le_bytes([fixed[26], fixed[27]]));
        let comment_len = u64::from(u16::from_le_bytes([fixed[28], fixed[29]]));

        scratch.resize(name_len, 0);
        reader.read_exact(&mut scratch)?;
        let is_dir = matches!(scratch.last(), Some(b'/') | Some(b'\\'));

        let uncompressed_size = if uncompressed_32 == u32::MAX && extra_len > 0 {
            scratch.resize(extra_len, 0);
            reader.read_exact(&mut scratch)?;
            zip64_uncompressed_size(&scratch).unwrap_or(u64::from(uncompressed_32))
        } else {
            if extra_len > 0 {
                reader.seek(SeekFrom::Current(extra_len as i64))?;
            }
            u64::from(uncompressed_32)
        };

        if comment_len > 0 {
            reader.seek(SeekFrom::Current(comment_len as i64))?;
        }

        if counts_toward_checksum(is_dir, uncompressed_size) {
            crc_bytes.extend_from_slice(&crc32.to_le_bytes());
        }
    }

    Ok(crc_bytes)
}

/// Parses the 64-bit uncompressed size from a ZIP64 extended information extra field (`0x0001`),
/// when `uncompressed_size` in the 32-bit central-directory header was `0xFFFF_FFFF`.
fn zip64_uncompressed_size(extra: &[u8]) -> Option<u64> {
    let mut pos = 0;
    while pos + 4 <= extra.len() {
        let header_id = u16::from_le_bytes([extra[pos], extra[pos + 1]]);
        let data_len = usize::from(u16::from_le_bytes([extra[pos + 2], extra[pos + 3]]));
        pos += 4;
        if pos + data_len > extra.len() {
            break;
        }
        if header_id == 0x0001 && data_len >= 8 {
            return Some(u64::from_le_bytes([
                extra[pos],
                extra[pos + 1],
                extra[pos + 2],
                extra[pos + 3],
                extra[pos + 4],
                extra[pos + 5],
                extra[pos + 6],
                extra[pos + 7],
            ]));
        }
        pos += data_len;
    }
    None
}

/// Validates that `path` is a readable `.pk3` (ZIP) archive and returns its unkeyed id Tech 3
/// pak checksum (the value servers publish in `sv_referencedPaks` / `sv_paks`).
pub fn pk3_file_checksum(path: &Path) -> Result<i32, VfsError> {
    let zip_err = |source| VfsError::Zip {
        path: path.to_path_buf(),
        source,
    };
    let file = File::open(path)?;
    let archive = ZipArchive::new(BufReader::new(file)).map_err(zip_err)?;
    let crc_bytes = if archive.has_duplicate_names() {
        let cd_start = archive.central_directory_start();
        let mut reader = archive.into_inner();
        collect_central_dir_crc_bytes(&mut reader, cd_start)?
    } else {
        let mut crc_bytes = Vec::with_capacity(archive.len() * 4);
        for i in 0..archive.len() {
            let entry = archive.by_index_data(i).map_err(zip_err)?;
            if counts_toward_checksum(entry.is_dir(), entry.size()) {
                crc_bytes.extend_from_slice(&entry.crc32().to_le_bytes());
            }
        }
        crc_bytes
    };
    Ok(com_block_checksum(&crc_bytes) as i32)
}

fn canonical_or_owned(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

#[inline]
fn cmp_ascii_ci(a: &str, b: &str) -> CmpOrdering {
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

/// Resolve a normalized lowercase VFS path inside a loose directory, falling back to
/// case-insensitive component matching on case-sensitive filesystems.
fn resolve_loose_file(dir: &DirLayer, normalized_path: &str) -> Option<PathBuf> {
    let mut segments = normalized_path.split('/');
    let first_segment = segments.next()?;
    let Some(candidates) = dir.top_level_entries.get(first_segment) else {
        // `base_path` directories are read-only, while runtime loose writes in `home_path`
        // read back through VFS are `.cfg` scripts (`writeconfig`). Skip the `PathBuf`
        // allocation and `stat` syscall whenever the top-level entry did not exist at mount.
        if dir.tier.is_home_dir() && normalized_path.ends_with(".cfg") {
            let direct = dir.root.join(normalized_path);
            if direct.is_file() {
                return Some(direct);
            }
        }
        return None;
    };

    let direct = dir.root.join(normalized_path);
    if direct.is_file() {
        return Some(direct);
    }

    let rest_segments: Vec<&str> = segments.collect();

    for top_path in candidates {
        let mut current = top_path.clone();
        let mut matched = true;
        for (idx, segment) in rest_segments.iter().enumerate() {
            let is_last = idx + 1 == rest_segments.len();
            let exact = current.join(segment);
            if (is_last && exact.is_file()) || (!is_last && exact.is_dir()) {
                current = exact;
                continue;
            }
            if !current.is_dir() {
                matched = false;
                break;
            }
            let Ok(entries) = fs::read_dir(&current) else {
                matched = false;
                break;
            };
            let mut found = None;
            for entry in entries.flatten() {
                if let Some(name) = entry.file_name().to_str()
                    && name.eq_ignore_ascii_case(segment)
                {
                    let p = entry.path();
                    if (is_last && p.is_file()) || (!is_last && p.is_dir()) {
                        found = Some(p);
                        break;
                    }
                }
            }
            if let Some(p) = found {
                current = p;
            } else {
                matched = false;
                break;
            }
        }
        if matched && current.is_file() {
            return Some(current);
        }
    }

    None
}

/// Resolve a normalized VFS directory inside a loose directory root (case-insensitively).
fn resolve_loose_dir(root: &Path, norm_dir: &str) -> Option<PathBuf> {
    if norm_dir.is_empty() {
        return root.is_dir().then(|| root.to_path_buf());
    }
    let direct = root.join(norm_dir);
    if direct.is_dir() {
        return Some(direct);
    }

    let mut current = root.to_path_buf();
    for segment in norm_dir.split('/') {
        let entries = fs::read_dir(&current).ok()?;
        let mut found = None;
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str()
                && name.eq_ignore_ascii_case(segment)
                && entry.path().is_dir()
            {
                found = Some(entry.path());
                break;
            }
        }
        current = found?;
    }

    current.is_dir().then_some(current)
}

/// Maximum directory nesting depth visited when listing loose files.
const MAX_LOOSE_WALK_DEPTH: usize = 32;

fn collect_loose_dir_files(
    root: &Path,
    norm_dir: &str,
    norm_ext: Option<&str>,
    recursive: bool,
    out: &mut BTreeSet<String>,
) -> Result<(), VfsError> {
    let Some(start_dir) = resolve_loose_dir(root, norm_dir) else {
        return Ok(());
    };
    walk_loose_dir(&start_dir, norm_dir, norm_ext, recursive, 0, out)
}

fn walk_loose_dir(
    disk_dir: &Path,
    vfs_prefix: &str,
    norm_ext: Option<&str>,
    recursive: bool,
    depth: usize,
    out: &mut BTreeSet<String>,
) -> Result<(), VfsError> {
    if depth >= MAX_LOOSE_WALK_DEPTH {
        tracing::warn!(
            dir = %disk_dir.display(),
            max_depth = MAX_LOOSE_WALK_DEPTH,
            "skipping loose directory walk beyond maximum recursion depth"
        );
        return Ok(());
    }
    for entry in fs::read_dir(disk_dir)? {
        let entry = entry?;
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_symlink() {
            continue;
        }
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
            continue;
        };
        let lower_name = name.to_ascii_lowercase();
        let vfs_path = if vfs_prefix.is_empty() {
            lower_name
        } else {
            format!("{vfs_prefix}/{lower_name}")
        };

        if file_type.is_dir() {
            if recursive {
                walk_loose_dir(&path, &vfs_path, norm_ext, true, depth + 1, out)?;
            }
        } else if file_type.is_file() {
            if vfs_prefix.is_empty()
                && (vfs_path.ends_with(".pk3") || vfs_path.ends_with(".pk3.tmp"))
            {
                continue;
            }
            if let Some(ext) = norm_ext
                && !vfs_path.ends_with(ext)
            {
                continue;
            }
            out.insert(vfs_path);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use flate2::Compression;
    use flate2::read::DeflateDecoder;
    use flate2::write::DeflateEncoder;

    use super::*;

    #[test]
    fn bounded_read_rejects_forged_declared_size_without_allocating() {
        let err =
            read_bounded(Cursor::new(b"tiny".to_vec()), u64::MAX, 1024, || "x".into()).unwrap_err();
        assert!(matches!(
            err,
            VfsError::EntryTooLarge { size: u64::MAX, .. }
        ));
    }

    #[test]
    fn bounded_read_stops_a_deflate_bomb_at_the_limit() {
        // 4 MiB of zeros compresses to a few KiB; the entry claims only 16 bytes.
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::best());
        encoder.write_all(&vec![0u8; 4 * 1024 * 1024]).unwrap();
        let bomb = encoder.finish().unwrap();
        assert!(bomb.len() < 64 * 1024);
        let limit = 64 * 1024;
        let err = read_bounded(DeflateDecoder::new(Cursor::new(bomb)), 16, limit, || {
            "bomb".into()
        })
        .unwrap_err();
        assert!(matches!(
            err,
            VfsError::EntryTooLarge { size, limit: l, .. } if size == limit + 1 && l == limit
        ));
    }

    #[test]
    fn bounded_read_accepts_entries_within_the_limit() {
        let data = b"textures/common/caulk".to_vec();
        let len = data.len() as u64;
        let out = read_bounded(Cursor::new(data.clone()), len, len, || "ok".into()).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn only_asset_reads_reference_a_pak() {
        for path in [
            "maps/oasis.bsp",
            "models/players/hud/head.md3",
            "textures/common/caulk.tga",
            "sound/world/alarm.wav",
            "cgame.mp.x86_64.so",
            "ui_mp_x86.dll",
            "maps/oasis.script",
        ] {
            assert!(read_references_pak(path), "{path} should reference its pak");
        }
        for path in [
            "scripts/common.shader",
            "scripts/oasis.arena",
            "maps/oasis_tc.txt",
            "autoexec.cfg",
            "ui/hud.config",
            "botfiles/bot.bot",
            "ui/main.menu",
            "scripts/oasis.campaign",
            "levelshots/oasis.tga",
            "levelshots/oasis_cc_automap.tga",
            "qagame.mp.x86_64.so",
            "qagame_mp_x86.dll",
        ] {
            assert!(
                !read_references_pak(path),
                "{path} must not reference its pak"
            );
        }
    }

    #[test]
    fn zero_byte_files_do_not_count_toward_the_pak_checksum() {
        assert!(counts_toward_checksum(false, 1));
        assert!(!counts_toward_checksum(false, 0));
        assert!(!counts_toward_checksum(true, 0));
    }

    /// Builds a minimal valid stored ZIP archive preserving duplicate entry names in the central
    /// directory (which `zip::ZipWriter` deduplicates).
    fn build_raw_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for &(name, data) in entries {
            let local_offset = out.len() as u32;
            let name_bytes = name.as_bytes();
            let crc = crate::checksum::crc32_bytes(data);
            let size = data.len() as u32;

            // Local file header (30 bytes + name + data)
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes()); // version needed
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&0u16.to_le_bytes()); // compression: stored
            out.extend_from_slice(&0u16.to_le_bytes()); // mod time
            out.extend_from_slice(&0u16.to_le_bytes()); // mod date
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&size.to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra len
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(data);

            // Central directory file header (46 bytes + name)
            central.extend_from_slice(&ZIP_CDFH_SIGNATURE);
            central.extend_from_slice(&20u16.to_le_bytes()); // version made by
            central.extend_from_slice(&20u16.to_le_bytes()); // version needed
            central.extend_from_slice(&0u16.to_le_bytes()); // flags
            central.extend_from_slice(&0u16.to_le_bytes()); // compression: stored
            central.extend_from_slice(&0u16.to_le_bytes()); // mod time
            central.extend_from_slice(&0u16.to_le_bytes()); // mod date
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&size.to_le_bytes());
            central.extend_from_slice(&size.to_le_bytes());
            central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes()); // extra len
            central.extend_from_slice(&0u16.to_le_bytes()); // comment len
            central.extend_from_slice(&0u16.to_le_bytes()); // disk start
            central.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            central.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            central.extend_from_slice(&local_offset.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }

        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        let count = entries.len() as u16;
        out.extend_from_slice(&central);

        // End of central directory record (22 bytes)
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // disk num
        out.extend_from_slice(&0u16.to_le_bytes()); // cd start disk
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&count.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out
    }

    #[test]
    fn duplicate_central_dir_entries_contribute_to_pak_checksum() {
        let entries: &[(&str, &[u8])] = &[
            ("ui/", b""),
            ("scripts/a.shader", b"shader-a"),
            ("ui/version_generated.h", b"#define VER 2862\n"),
            ("empty.txt", b""),
            ("scripts/b.shader", b"shader-b"),
            ("ui/version_generated.h", b"#define VER 2862\n"),
        ];
        let zip_bytes = build_raw_stored_zip(entries);

        let dir = std::env::temp_dir().join(format!(
            "etgold-vfs-dup-cd-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let legacy_dir = dir.join("legacy");
        fs::create_dir_all(&legacy_dir).unwrap();
        let pk3_path = legacy_dir.join("legacy_dup.pk3");
        fs::write(&pk3_path, &zip_bytes).unwrap();

        // Expected checksum includes BOTH copies of `ui/version_generated.h`, in archive order,
        // excluding the directory and 0-byte file — matching id Tech 3 `FS_LoadZipFile`.
        let expected_crcs: Vec<u32> = entries
            .iter()
            .filter(|(name, data)| !name.ends_with('/') && !data.is_empty())
            .map(|(_, data)| crate::checksum::crc32_bytes(data))
            .collect();
        assert_eq!(expected_crcs.len(), 4);
        let expected_crc_bytes = crate::checksum::encode_crc32_table(&expected_crcs);
        let expected_checksum = com_block_checksum(&expected_crc_bytes) as i32;
        let feed = 0x1234_5678u32;
        let expected_pure = com_block_checksum_key(&expected_crc_bytes, feed) as i32;

        // Sanity-check that `ZipArchive` alone would have produced a different checksum.
        let dedup_crcs = [expected_crcs[0], expected_crcs[1], expected_crcs[2]];
        let dedup_checksum =
            com_block_checksum(&crate::checksum::encode_crc32_table(&dedup_crcs)) as i32;
        assert_ne!(expected_checksum, dedup_checksum);

        // 1. Standalone file checksum (used by HTTP/UDP/mirror download verification).
        assert_eq!(pk3_file_checksum(&pk3_path).unwrap(), expected_checksum);

        // 2. Mounted VFS checksum, pure checksum, and file reads.
        let mut vfs = Vfs::mount(VfsConfig::new(&dir, &dir, "legacy")).unwrap();
        let pak = vfs
            .paks()
            .into_iter()
            .find(|p| p.name == "legacy_dup")
            .expect("mounted legacy_dup.pk3");
        assert_eq!(pak.checksum, expected_checksum);

        vfs.set_pure_server(
            feed,
            &[expected_checksum],
            &["legacy/legacy_dup".to_owned()],
        );
        let pak_pure = vfs
            .paks()
            .into_iter()
            .find(|p| p.name == "legacy_dup")
            .expect("pure legacy_dup.pk3");
        assert_eq!(pak_pure.pure_checksum, expected_pure);
        assert_eq!(
            vfs.read_string("ui/version_generated.h").unwrap(),
            "#define VER 2862\n"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip64_uncompressed_size_parses_extended_info_field() {
        let mut extra = Vec::new();
        // Unrelated extra field (0x5455, 4 bytes)
        extra.extend_from_slice(&0x5455u16.to_le_bytes());
        extra.extend_from_slice(&4u16.to_le_bytes());
        extra.extend_from_slice(&[1, 2, 3, 4]);
        // ZIP64 extended information extra field (0x0001, 8 bytes)
        extra.extend_from_slice(&0x0001u16.to_le_bytes());
        extra.extend_from_slice(&8u16.to_le_bytes());
        extra.extend_from_slice(&5_000_000_000u64.to_le_bytes());

        assert_eq!(zip64_uncompressed_size(&extra), Some(5_000_000_000));
        assert_eq!(zip64_uncompressed_size(&[]), None);
    }

    #[cfg(unix)]
    #[test]
    fn walk_loose_dir_skips_symlink_cycles() {
        let dir = std::env::temp_dir().join(format!(
            "etgold-vfs-symlink-cycle-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let sub = dir.join("etmain/a/sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(dir.join("etmain/a/ok.txt"), b"ok").unwrap();
        std::os::unix::fs::symlink(dir.join("etmain/a"), sub.join("loop")).unwrap();

        let vfs = Vfs::mount(VfsConfig::new(&dir, &dir, "etmain")).unwrap();
        let files = vfs.list_files_recursive("", None).unwrap();
        assert_eq!(files, vec!["a/ok.txt"]);

        let _ = fs::remove_dir_all(&dir);
    }
}
