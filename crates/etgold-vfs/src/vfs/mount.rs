use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, RwLock};

use crate::error::VfsError;
use crate::path::{DLCACHE_DIR, validate_game_dir};
use crate::pure::{PakInfo, PureState};

use super::fingerprint::disk_pak_fingerprint;
use super::pk3::{ArchivePool, MAX_OPEN_PK3_HANDLES, Pk3Layer, index_pk3};
use super::{
    DirLayer, LayerIndex, LayerTier, Vfs, VfsConfig, canonical_or_owned, cmp_ascii_ci, is_pk3_file,
    list, loose,
};

struct MountCollector {
    dir_layers: Vec<Arc<DirLayer>>,
    pk3_layers: Vec<Arc<Pk3Layer>>,
    pk3_pure_checksums: Vec<i32>,
    pk3_referenced: Vec<AtomicBool>,
    all_pk3_paths: HashSet<Arc<str>>,
    archive_pool: Arc<ArchivePool>,
    seen_dirs: HashSet<PathBuf>,
    seen_paks: HashSet<PathBuf>,
}

impl MountCollector {
    fn new() -> Self {
        Self {
            dir_layers: Vec::new(),
            pk3_layers: Vec::new(),
            pk3_pure_checksums: Vec::new(),
            pk3_referenced: Vec::new(),
            all_pk3_paths: HashSet::new(),
            archive_pool: Arc::new(ArchivePool::new(MAX_OPEN_PK3_HANDLES)),
            seen_dirs: HashSet::new(),
            seen_paks: HashSet::new(),
        }
    }

    fn push_pk3(&mut self, layer: Pk3Layer, open_archive: Option<super::pk3::Pk3ZipArchive>) {
        register_pk3_paths(&mut self.all_pk3_paths, &layer);
        if let Some(archive) = open_archive {
            self.archive_pool.insert_if_room(layer.id, archive);
        }
        self.pk3_pure_checksums.push(layer.info.pure_checksum);
        self.pk3_referenced.push(AtomicBool::new(false));
        self.pk3_layers.push(Arc::new(layer));
    }

    fn index_pk3_paths(
        &mut self,
        mut paths: Vec<PathBuf>,
        game_name: &str,
        pk3_tier: LayerTier,
        quarantined: bool,
    ) {
        // Reverse lexicographical order (case-insensitive, matching W:ET Q_stricmp).
        sort_pk3_paths_desc(&mut paths);
        let unique_paths: Vec<PathBuf> = paths
            .into_iter()
            .filter(|pk3_path| self.seen_paks.insert(canonical_or_owned(pk3_path)))
            .collect();
        if unique_paths.is_empty() {
            return;
        }
        let workers = std::thread::available_parallelism()
            .map(std::num::NonZeroUsize::get)
            .unwrap_or(1)
            .min(4);
        if unique_paths.len() >= 4 && workers > 1 {
            // Parse ZIP central directories and MD4 checksums concurrently across worker threads,
            // then push in the exact deterministic reverse-lexicographical order.
            let intern_pool = &self.all_pk3_paths;
            let chunk_size = unique_paths.len().div_ceil(workers);
            let mut results = Vec::with_capacity(workers);
            std::thread::scope(|scope| {
                let handles: Vec<_> = unique_paths
                    .chunks(chunk_size)
                    .map(|chunk| {
                        scope.spawn(move || {
                            chunk
                                .iter()
                                .map(|pk3_path| {
                                    let res = index_pk3(
                                        pk3_path,
                                        game_name,
                                        pk3_tier,
                                        0,
                                        quarantined,
                                        false,
                                        intern_pool,
                                    );
                                    (pk3_path.clone(), res)
                                })
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect();
                for handle in handles {
                    if let Ok(chunk_res) = handle.join() {
                        results.push(chunk_res);
                    }
                }
            });
            for chunk_res in results {
                for (pk3_path, res) in chunk_res {
                    match res {
                        Ok((layer, open_archive)) => self.push_pk3(layer, open_archive),
                        Err(err) => tracing::warn!(
                            path = %pk3_path.display(),
                            error = %err,
                            quarantined,
                            "skipping unreadable PK3 archive during VFS mount"
                        ),
                    }
                }
            }
            return;
        }
        for pk3_path in unique_paths {
            match index_pk3(
                &pk3_path,
                game_name,
                pk3_tier,
                0,
                quarantined,
                false,
                &self.all_pk3_paths,
            ) {
                Ok((layer, open_archive)) => self.push_pk3(layer, open_archive),
                Err(err) => tracing::warn!(
                    path = %pk3_path.display(),
                    error = %err,
                    quarantined,
                    "skipping unreadable PK3 archive during VFS mount"
                ),
            }
        }
    }

    fn mount_game_root(
        &mut self,
        root: &Path,
        game_name: &str,
        dir_tier: LayerTier,
        pk3_tier: LayerTier,
    ) -> Result<(), VfsError> {
        if root.as_os_str().is_empty() {
            return Ok(());
        }
        let game_path = root.join(game_name);
        if !game_path.is_dir() {
            return Ok(());
        }
        let canon_dir = canonical_or_owned(&game_path);
        if !self.seen_dirs.insert(canon_dir) {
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
        let existing_top_dirs: HashSet<String> = loose_index
            .subdirs
            .get("")
            .map(|dirs| dirs.iter().cloned().collect())
            .unwrap_or_default();
        self.dir_layers.push(Arc::new(DirLayer {
            tier: dir_tier,
            root: game_path.clone(),
            files: loose_index.files,
            subdirs: loose_index.subdirs,
            shader_files,
            existing_top_dirs,
        }));

        self.index_pk3_paths(loose_index.pk3_paths, game_name, pk3_tier, false);

        // Index quarantined autodownloads under `<homepath>/<game>/dlcache/` without activating
        // them in unpure / menu sessions (`ET:Legacy 2.77+` container isolation).
        if dir_tier.is_home_dir() {
            let dlcache_path = game_path.join(DLCACHE_DIR);
            if dlcache_path.is_dir() {
                match fs::read_dir(&dlcache_path) {
                    Ok(entries) => self.index_pk3_paths(
                        entries
                            .flatten()
                            .map(|entry| entry.path())
                            .filter(|path| is_pk3_file(path))
                            .collect(),
                        game_name,
                        pk3_tier,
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
    }

    fn mount_client_managed_paks(&mut self, paths: &[PathBuf]) {
        if paths.is_empty() {
            return;
        }
        let group: Result<Vec<_>, _> = paths
            .iter()
            .filter(|path| self.seen_paks.insert(canonical_or_owned(path)))
            .map(|path| {
                index_pk3(
                    path,
                    "etmain",
                    LayerTier::HomeEtmainPk3,
                    0,
                    false,
                    true,
                    &self.all_pk3_paths,
                )
            })
            .collect();
        match group {
            Ok(group) => {
                for (layer, open_archive) in group {
                    self.push_pk3(layer, open_archive);
                }
            }
            Err(err) => tracing::warn!(%err, "skipping unreadable client-managed PK3 group"),
        }
    }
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

        let mut collector = MountCollector::new();

        if !game_dir.eq_ignore_ascii_case("etmain") {
            collector.mount_game_root(
                &config.home_path,
                &game_dir,
                LayerTier::HomeGameDir,
                LayerTier::HomeGamePk3,
            )?;
            collector.mount_game_root(
                &config.base_path,
                &game_dir,
                LayerTier::BaseGameDir,
                LayerTier::BaseGamePk3,
            )?;
        }

        if let Some(base_game) = &base_game {
            collector.mount_game_root(
                &config.home_path,
                base_game,
                LayerTier::HomeBaseGameDir,
                LayerTier::HomeBaseGamePk3,
            )?;
            collector.mount_game_root(
                &config.base_path,
                base_game,
                LayerTier::BaseBaseGameDir,
                LayerTier::BaseBaseGamePk3,
            )?;
        }

        collector.mount_game_root(
            &config.home_path,
            "etmain",
            LayerTier::HomeEtmainDir,
            LayerTier::HomeEtmainPk3,
        )?;
        collector.mount_game_root(
            &config.base_path,
            "etmain",
            LayerTier::BaseEtmainDir,
            LayerTier::BaseEtmainPk3,
        )?;
        collector.mount_client_managed_paks(paths);

        let fingerprint = disk_pak_fingerprint(&config, paths);
        let client_managed_paks: Arc<[PathBuf]> = Arc::from(paths);

        let mut vfs = Self {
            config,
            dir_layers: collector.dir_layers,
            pk3_layers: collector.pk3_layers,
            pk3_pure_checksums: collector.pk3_pure_checksums,
            pk3_referenced: collector.pk3_referenced,
            ordered_layers: Vec::new(),
            ordered_dir_ranks: Vec::new(),
            ordered_pk3_ranks: Vec::new(),
            all_pk3_paths: Arc::new(collector.all_pk3_paths),
            archive_pool: collector.archive_pool,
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
            active_layer_sig: 0,
        };
        vfs.sort_layers();
        Ok(vfs)
    }

    /// Creates an unscoped [`Vfs`] shell sharing indexed layers via `Arc` without building
    /// `pk3_index` yet (`pk3_index_dirty = true`).
    fn rescoped_shell(&self) -> Self {
        let pk3_pure_checksums = self
            .pk3_layers
            .iter()
            .map(|pk3| pk3.info.pure_checksum)
            .collect();
        let pk3_referenced = (0..self.pk3_layers.len())
            .map(|_| AtomicBool::new(false))
            .collect();
        Self {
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
            active_layer_sig: 0,
        }
    }

    /// Creates a lightweight unscoped view sharing every indexed loose-directory layer, `.pk3`
    /// central-directory index, interned path set, and open-handle pool via `Arc` without opening
    /// any archive or scanning the filesystem.
    ///
    /// The returned [`Vfs`] starts unscoped (`sv_pure 0`, no server/map scope, fresh per-instance
    /// `referenced_paks` and feed-0 `pure_checksum` state) and is ready for
    /// [`Self::set_local_map_scope`], [`Self::set_unpure_server_scope`], or
    /// [`Self::set_pure_server_with_referenced`]. Mutating scope or pure state on the returned
    /// instance never affects `self` or concurrent readers holding an older `Arc<Vfs>`.
    #[must_use]
    pub fn rescoped(&self) -> Self {
        let mut vfs = self.rescoped_shell();
        vfs.rebuild_active_pk3_indices();
        vfs.refresh_active_layer_signature();
        vfs
    }

    /// Creates a lightweight rescoped view sharing every indexed layer via `Arc` and runs
    /// `configure` before building the active overlay index once, skipping any wasted intermediate
    /// unpure index build.
    #[must_use]
    pub fn rescoped_with(&self, configure: impl FnOnce(&mut Self)) -> Self {
        let mut vfs = self.rescoped_shell();
        configure(&mut vfs);
        if !vfs.is_pure && vfs.pk3_index_dirty {
            vfs.rebuild_active_pk3_indices();
        }
        if vfs.active_layer_sig == 0 {
            vfs.refresh_active_layer_signature();
        }
        vfs
    }

    /// Creates a lightweight rescoped view directly configured for a local offline map scope
    /// without building an intermediate unscoped `pk3_index`.
    #[must_use]
    pub fn rescoped_for_local_map(&self, map_name: Option<&str>) -> Self {
        self.rescoped_with(|vfs| vfs.set_local_map_scope(map_name))
    }

    /// Creates a lightweight rescoped view directly configured for an unpure server or demo scope
    /// without building an intermediate unscoped `pk3_index`.
    #[must_use]
    pub fn rescoped_for_unpure_server(
        &self,
        sv_referenced_paks: &[i32],
        active_map: Option<&str>,
    ) -> Self {
        self.rescoped_with(|vfs| vfs.set_unpure_server_scope(sv_referenced_paks, active_map))
    }

    /// Creates a lightweight rescoped view directly configured for `sv_pure 1` without building an
    /// intermediate unscoped `pk3_index`.
    #[must_use]
    pub fn rescoped_for_pure_server_with_referenced(
        &self,
        checksum_feed: u32,
        sv_paks: &[i32],
        sv_pak_names: &[String],
        sv_referenced_paks: &[i32],
        active_map: Option<&str>,
    ) -> Self {
        self.rescoped_with(|vfs| {
            vfs.set_pure_server_with_referenced(
                checksum_feed,
                sv_paks,
                sv_pak_names,
                sv_referenced_paks,
                active_map,
            );
        })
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
        self.refresh_active_layer_signature();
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
        if !self.is_pure {
            self.refresh_active_layer_signature();
        }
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

fn register_pk3_paths(all_paths: &mut HashSet<Arc<str>>, layer: &Pk3Layer) {
    for path in layer.entries.keys() {
        if !all_paths.contains(path) {
            all_paths.insert(Arc::clone(path));
        }
    }
}

fn sort_pk3_paths_desc(paths: &mut [PathBuf]) {
    paths.sort_by(|a, b| {
        let a_name = a.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        let b_name = b.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        cmp_ascii_ci(b_name, a_name).then_with(|| b_name.cmp(a_name))
    });
}
