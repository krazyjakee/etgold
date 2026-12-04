//! Directory listings across the active layers.

use std::collections::{BTreeSet, HashSet};

use super::loose::{collect_loose_dir_files, collect_loose_subdirs};
use super::pk3::Pk3Layer;
use super::{LayerIndex, Vfs};
use crate::error::VfsError;
use crate::path::normalize_vfs_dir;

/// File extensions recognized as discoverable playable maps by [`Vfs::list_discoverable_maps`].
const DISCOVERABLE_MAP_EXTS: &[&str] = &[".bsp", ".egw"];

impl Vfs {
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
                    dir_layer,
                    &norm_dir,
                    norm_ext.as_deref(),
                    false,
                    &mut results,
                );
            }
        }

        for pk3 in &self.pk3_layers {
            if !pk3.is_base_game_layer() {
                continue;
            }
            results.extend(
                pk3.matching_entries(&norm_dir, norm_ext.as_deref(), false)
                    .map(str::to_owned),
            );
        }

        Ok(results.into_iter().collect())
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

    /// List deduplicated, sorted immediate subdirectory names directly inside `dir` across active
    /// VFS layers (id Tech 3 `FS_GetFileList(..., "/")` semantics).
    ///
    /// Returned names are relative to `dir` (no leading `dir/` prefix and no trailing `/`).
    /// Respects `sv_pure 1`, `dlcache` quarantine, and active map-pak scoping.
    pub fn list_dirs(&self, dir: &str) -> Result<Vec<String>, VfsError> {
        let norm_dir = normalize_vfs_dir(dir)?;
        let mut results = BTreeSet::new();

        if self.is_pure {
            for &idx in &self.pure_pk3_indices {
                let pk3 = &self.pk3_layers[idx];
                results.extend(pk3.matching_subdirs(&norm_dir).map(str::to_owned));
            }
            return Ok(results.into_iter().collect());
        }

        for dir_layer in &self.dir_layers {
            collect_loose_subdirs(dir_layer, &norm_dir, &mut results);
        }

        for &idx in &self.active_pk3_indices {
            let pk3 = &self.pk3_layers[idx];
            results.extend(pk3.matching_subdirs(&norm_dir).map(str::to_owned));
        }

        Ok(results.into_iter().collect())
    }

    /// List deduplicated, sorted entries directly inside `dir` using canonical id Tech 3
    /// `FS_GetFileList` semantics:
    ///
    /// - When `ext` is `Some("/")`, returns immediate subdirectory names directly beneath `dir`
    ///   (equivalent to [`Self::list_dirs`]).
    /// - Otherwise returns filenames directly inside `dir` with the leading normalized `dir/`
    ///   prefix stripped (e.g. `"cmpgn_centraleurope.campaign"` instead of
    ///   `"scripts/cmpgn_centraleurope.campaign"`).
    /// - Respects `sv_pure 1`, `dlcache` quarantine, and active map-pak scoping.
    pub fn get_file_list(&self, dir: &str, ext: Option<&str>) -> Result<Vec<String>, VfsError> {
        if ext.is_some_and(|e| e.trim() == "/") {
            return self.list_dirs(dir);
        }
        let norm_dir = normalize_vfs_dir(dir)?;
        let files = self.list_files_inner(dir, ext, false)?;
        if norm_dir.is_empty() {
            return Ok(files);
        }
        let prefix = format!("{norm_dir}/");
        Ok(files
            .into_iter()
            .map(|entry| entry.strip_prefix(&prefix).unwrap_or(&entry).to_owned())
            .collect())
    }

    /// List deduplicated, sorted `"maps/<name>.bsp"` and `"maps/<name>.egw"` paths available for
    /// map pickers, `/map` completion, and Call Vote -> Map menus.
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
                results.extend(
                    pk3.matching_entries_multi_ext("maps", DISCOVERABLE_MAP_EXTS, false)
                        .map(str::to_owned),
                );
            }
            return Ok(results.into_iter().collect());
        }

        // Single pass per loose directory (avoids calling `fs::read_dir` twice per dir) and
        // single pass per `.pk3` entry table (avoids scanning every archive twice).
        let mut loose_scratch = BTreeSet::new();
        for dir_layer in &self.dir_layers {
            loose_scratch.clear();
            collect_loose_dir_files(dir_layer, "maps", None, false, &mut loose_scratch);
            for path in &loose_scratch {
                if has_any_ext(path, DISCOVERABLE_MAP_EXTS) {
                    results.insert(path.clone());
                }
            }
        }
        for pk3 in &self.pk3_layers {
            results.extend(
                pk3.matching_entries_multi_ext("maps", DISCOVERABLE_MAP_EXTS, false)
                    .map(str::to_owned),
            );
        }
        Ok(results.into_iter().collect())
    }

    /// List deduplicated, sorted normalized VFS file paths directly inside `dir`, looking past
    /// active map-pak scoping (e.g. for `scripts/*.arena` map-vote metadata across all server
    /// paks).
    ///
    /// - When `sv_pure 1` is active, scans every `sv_paks`-authorized pak on disk.
    /// - When unpure, scans all loose directories and all indexed `.pk3` archives.
    pub fn list_discoverable_files(
        &self,
        dir: &str,
        ext: Option<&str>,
    ) -> Result<Vec<String>, VfsError> {
        let norm_dir = normalize_vfs_dir(dir)?;
        let norm_ext = normalize_extension(ext);
        let ext = norm_ext.as_deref();
        let mut results = BTreeSet::new();
        if self.is_pure {
            for &idx in &self.pure_all_pk3_indices {
                let pk3 = &self.pk3_layers[idx];
                results.extend(
                    pk3.matching_entries(&norm_dir, ext, false)
                        .map(str::to_owned),
                );
            }
            return Ok(results.into_iter().collect());
        }

        for dir_layer in &self.dir_layers {
            collect_loose_dir_files(dir_layer, &norm_dir, ext, false, &mut results);
        }
        for pk3 in &self.pk3_layers {
            results.extend(
                pk3.matching_entries(&norm_dir, ext, false)
                    .map(str::to_owned),
            );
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
                let pk3 = &self.pk3_layers[idx];
                for path in pk3.entries_in_archive_order(&norm_dir, norm_ext.as_deref()) {
                    if !seen.contains(path) {
                        let owned = path.to_owned();
                        seen.insert(owned.clone());
                        out.push(owned);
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
                        &self.dir_layers[idx],
                        &norm_dir,
                        norm_ext.as_deref(),
                        false,
                        &mut files,
                    );
                    for path in files {
                        if !seen.contains(&path) {
                            seen.insert(path.clone());
                            out.push(path);
                        }
                    }
                }
                LayerIndex::Pk3(idx) => {
                    if !self.active_pk3_mask.get(idx).copied().unwrap_or(false) {
                        continue;
                    }
                    let pk3 = &self.pk3_layers[idx];
                    for path in pk3.entries_in_archive_order(&norm_dir, norm_ext.as_deref()) {
                        if !seen.contains(path) {
                            let owned = path.to_owned();
                            seen.insert(owned.clone());
                            out.push(owned);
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
        let ext = norm_ext.as_deref();
        let mut results = BTreeSet::new();

        if self.is_pure {
            for &idx in &self.pure_pk3_indices {
                let pk3 = &self.pk3_layers[idx];
                results.extend(
                    pk3.matching_entries(&norm_dir, ext, recursive)
                        .map(str::to_owned),
                );
            }
            return Ok(results.into_iter().collect());
        }

        for dir_layer in &self.dir_layers {
            collect_loose_dir_files(dir_layer, &norm_dir, ext, recursive, &mut results);
        }

        for &idx in &self.active_pk3_indices {
            let pk3 = &self.pk3_layers[idx];
            results.extend(
                pk3.matching_entries(&norm_dir, ext, recursive)
                    .map(str::to_owned),
            );
        }

        Ok(results.into_iter().collect())
    }
}

impl Pk3Layer {
    fn matching_entries<'a>(
        &'a self,
        dir: &'a str,
        ext: Option<&'a str>,
        recursive: bool,
    ) -> impl Iterator<Item = &'a str> {
        self.entries
            .keys()
            .map(AsRef::<str>::as_ref)
            .filter(move |path| matches_dir_and_ext(path, dir, ext, recursive))
    }

    fn matching_entries_multi_ext<'a>(
        &'a self,
        dir: &'a str,
        exts: &'a [&'a str],
        recursive: bool,
    ) -> impl Iterator<Item = &'a str> {
        self.entries
            .keys()
            .map(AsRef::<str>::as_ref)
            .filter(move |path| matches_dir_and_exts(path, dir, exts, recursive))
    }

    fn matching_subdirs<'a>(&'a self, dir: &'a str) -> impl Iterator<Item = &'a str> {
        self.entries
            .keys()
            .filter_map(move |path| immediate_subdir(path, dir))
    }

    /// Entries directly inside `dir` (with extension `ext`) in central-directory order.
    fn entries_in_archive_order(&self, dir: &str, ext: Option<&str>) -> Vec<&str> {
        let mut entries: Vec<(&str, usize)> = self
            .entries
            .iter()
            .filter(|(path, _)| matches_dir_and_ext(path, dir, ext, false))
            .map(|(path, &zip_index)| (path.as_ref(), zip_index))
            .collect();
        entries.sort_by_key(|&(_, zip_index)| zip_index);
        entries.into_iter().map(|(path, _)| path).collect()
    }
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

#[inline]
fn has_any_ext(normalized_path: &str, exts: &[&str]) -> bool {
    exts.iter().any(|ext| normalized_path.ends_with(ext))
}

fn matches_dir_only(normalized_path: &str, norm_dir: &str, recursive: bool) -> bool {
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
    true
}

pub(super) fn matches_dir_and_ext(
    normalized_path: &str,
    norm_dir: &str,
    norm_ext: Option<&str>,
    recursive: bool,
) -> bool {
    if !matches_dir_only(normalized_path, norm_dir, recursive) {
        return false;
    }
    if let Some(ext) = norm_ext
        && !normalized_path.ends_with(ext)
    {
        return false;
    }
    true
}

fn matches_dir_and_exts(
    normalized_path: &str,
    norm_dir: &str,
    exts: &[&str],
    recursive: bool,
) -> bool {
    matches_dir_only(normalized_path, norm_dir, recursive) && has_any_ext(normalized_path, exts)
}

fn immediate_subdir<'a>(normalized_path: &'a str, norm_dir: &str) -> Option<&'a str> {
    let remainder = if norm_dir.is_empty() {
        normalized_path
    } else {
        normalized_path.strip_prefix(norm_dir)?.strip_prefix('/')?
    };
    let (subdir, _) = remainder.split_once('/')?;
    (!subdir.is_empty()).then_some(subdir)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;
    use std::path::PathBuf;

    use zip::write::SimpleFileOptions;
    use zip::{CompressionMethod, ZipWriter};

    use crate::{Vfs, VfsConfig};

    struct TempDirGuard(PathBuf);

    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn single_pass_list_discoverable_maps_merges_bsp_and_egw_from_loose_and_pk3() {
        let root = std::env::temp_dir().join(format!(
            "etgold-vfs-list-maps-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _guard = TempDirGuard(root.clone());

        // Loose maps in etmain/maps (mixed case, non-map files, and nested subdir to ignore).
        let loose_maps = root.join("etmain/maps");
        fs::create_dir_all(loose_maps.join("nested")).unwrap();
        fs::write(loose_maps.join("Oasis.BSP"), b"IBSP").unwrap();
        fs::write(loose_maps.join("iron_valley.egw"), b"version = 1\n").unwrap();
        fs::write(loose_maps.join("oasis.script"), b"game_manager {}").unwrap();
        fs::write(loose_maps.join("nested/ignored.bsp"), b"IBSP").unwrap();

        // Packaged maps in a .pk3 archive (including duplicate oasis.bsp to verify dedup).
        let pk3_path = root.join("etmain/pak_test.pk3");
        let file = fs::File::create(&pk3_path).unwrap();
        let mut writer = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for (name, bytes) in [
            ("maps/oasis.bsp", b"IBSP".as_slice()),
            ("maps/goldrush.bsp", b"IBSP".as_slice()),
            ("maps/valley_west.egw", b"version = 1\n".as_slice()),
            ("maps/goldrush.txt", b"readme".as_slice()),
            ("maps/sub/skip.egw", b"version = 1\n".as_slice()),
        ] {
            writer.start_file(name, opts).unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();

        let vfs = Vfs::mount(VfsConfig::new(&root, &root, "etmain")).unwrap();
        let maps = vfs.list_discoverable_maps().unwrap();
        assert_eq!(
            maps,
            vec![
                "maps/goldrush.bsp",
                "maps/iron_valley.egw",
                "maps/oasis.bsp",
                "maps/valley_west.egw",
            ]
        );
    }
}
