use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

use etgold_vfs::{normalize_vfs_dir, normalize_vfs_path};

use super::ServerState;
use crate::server::MAX_GAME_FILE_HANDLES;
use crate::server::io_helpers::{
    AsyncAppendLogWriter, OpenGameFile, direct_stem, ext_matches_ci, strip_dir_prefix,
    synthesize_egw_arena,
};

impl ServerState {
    pub(in crate::server) fn shutdown_async_log_writer(&mut self) {
        if let Some(mut writer) = self.async_log_writer.take() {
            writer.shutdown();
        }
    }

    pub(in crate::server) fn home_game_dir(&self) -> Option<PathBuf> {
        if self.config.fs_homepath.as_os_str().is_empty() {
            return None;
        }
        let raw_game = self.config.fs_game.trim();
        let game_dir = if raw_game.is_empty() {
            "etmain"
        } else {
            raw_game
        };
        let mut comps = Path::new(game_dir).components();
        match (comps.next(), comps.next()) {
            (Some(Component::Normal(_)), None) => Some(self.config.fs_homepath.join(game_dir)),
            _ => None,
        }
    }

    pub(in crate::server) fn resolve_home_file_path(&self, vfs_path: &str) -> Option<PathBuf> {
        let base = self.home_game_dir()?;
        let normalized = normalize_vfs_path(vfs_path).ok()?;
        let rel = Path::new(&normalized);
        if !rel.components().all(|c| matches!(c, Component::Normal(_))) {
            return None;
        }
        Some(base.join(rel))
    }

    fn alloc_file_handle(&mut self) -> Option<i32> {
        if self.open_files.len() >= MAX_GAME_FILE_HANDLES {
            return None;
        }
        for _ in 0..=MAX_GAME_FILE_HANDLES {
            let candidate = self.next_file_handle.max(1);
            self.next_file_handle = candidate.wrapping_add(1).max(1);
            if !self.open_files.contains_key(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    pub(super) fn fs_get_file_list_impl(&self, dir: &str, ext: &str) -> Vec<String> {
        let norm_dir = normalize_vfs_dir(dir).unwrap_or_default();
        let ext_opt = (!ext.trim().is_empty()).then_some(ext);
        let dirs_only = ext_opt.is_some_and(|e| e.trim() == "/");
        let mut files = BTreeSet::new();

        if !dirs_only && norm_dir == "maps" && ext_matches_ci(ext_opt, "bsp") {
            for path in self.vfs.list_discoverable_maps().unwrap_or_default() {
                let rel = strip_dir_prefix(&path, "maps");
                if ext_opt.is_none() || rel.ends_with(".bsp") {
                    files.insert(rel.to_owned());
                }
                if let Some(stem) = rel.strip_suffix(".egw") {
                    // Expose ETGold World (`.egw`) maps as `.bsp` entries so stock `qagame`
                    // map-vote discovery sees them alongside classic maps.
                    files.insert(format!("{stem}.bsp"));
                }
            }
        } else if !dirs_only && norm_dir == "scripts" && ext_matches_ci(ext_opt, "arena") {
            for path in self
                .vfs
                .list_discoverable_files("scripts", ext_opt)
                .unwrap_or_default()
            {
                files.insert(strip_dir_prefix(&path, "scripts").to_owned());
            }
            for path in self.vfs.list_discoverable_maps().unwrap_or_default() {
                if let Some(stem) = strip_dir_prefix(&path, "maps").strip_suffix(".egw") {
                    files.insert(format!("{stem}.arena"));
                }
            }
        } else {
            files.extend(self.vfs.get_file_list(dir, ext_opt).unwrap_or_default());
        }

        // Also include live files/dirs written at runtime under `fs_homepath/<fs_game>`.
        if let Some(home_root) = self.home_game_dir() {
            let target_dir = if norm_dir.is_empty() {
                home_root
            } else {
                home_root.join(&norm_dir)
            };
            let norm_ext = (!dirs_only)
                .then(|| {
                    ext_opt.map(|e| {
                        let lower = e.trim().to_ascii_lowercase();
                        if lower.starts_with('.') {
                            lower
                        } else {
                            format!(".{lower}")
                        }
                    })
                })
                .flatten();
            if let Ok(entries) = fs::read_dir(&target_dir) {
                for entry in entries.flatten() {
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    if dirs_only {
                        if !ft.is_dir() {
                            continue;
                        }
                    } else if !ft.is_file() {
                        continue;
                    }
                    let Some(name) = entry.file_name().to_str().map(str::to_ascii_lowercase) else {
                        continue;
                    };
                    if dirs_only && norm_dir.is_empty() && name == "dlcache" {
                        continue;
                    }
                    if let Some(ref wanted_ext) = norm_ext
                        && !name.ends_with(wanted_ext)
                    {
                        continue;
                    }
                    files.insert(name);
                }
            }
        }

        files.into_iter().collect()
    }

    pub(super) fn fs_open_read_impl(&mut self, path: &str) -> Option<(i32, i32)> {
        if self.open_files.len() >= MAX_GAME_FILE_HANDLES {
            return None;
        }
        // Check live writable `fs_homepath/<fs_game>` first so runtime writes (e.g. `qagame`
        // session JSON files) are immediately readable even if the directory did not exist at
        // VFS mount time.
        let data = if let Some(home_path) = self.resolve_home_file_path(path)
            && home_path.is_file()
        {
            fs::read(&home_path).ok()?
        } else if let Ok(bytes) = self.vfs.read_bytes(path) {
            bytes
        } else {
            let norm = normalize_vfs_path(path).ok()?;
            if let Some(stem) = direct_stem(&norm, "maps/", ".bsp") {
                // `qagame` probes `maps/<name>.bsp` for `callvote map` and `GT_WOLF_MAPVOTE`;
                // look past active-map scoping and accept ETGold World (`maps/<name>.egw`) maps.
                self.vfs
                    .read_discoverable_bytes(&norm)
                    .or_else(|_| {
                        self.vfs
                            .read_discoverable_bytes(&format!("maps/{stem}.egw"))
                    })
                    .ok()?
            } else {
                let stem = direct_stem(&norm, "scripts/", ".arena")?;
                // Look past active-map scoping for `.arena` scripts in custom map paks, and
                // synthesize a fallback `.arena` for `.egw` maps that do not ship one.
                if let Ok(bytes) = self.vfs.read_discoverable_bytes(&norm) {
                    bytes
                } else {
                    let egw_bytes = self
                        .vfs
                        .read_discoverable_bytes(&format!("maps/{stem}.egw"))
                        .ok()?;
                    synthesize_egw_arena(stem, &egw_bytes).into_bytes()
                }
            }
        };
        let len = i32::try_from(data.len()).ok()?;
        let handle = self.alloc_file_handle()?;
        self.open_files
            .insert(handle, OpenGameFile::Read { data, cursor: 0 });
        Some((handle, len))
    }

    pub(super) fn fs_open_write_impl(
        &mut self,
        path: &str,
        append: bool,
        sync: bool,
    ) -> Option<i32> {
        if self.open_files.len() >= MAX_GAME_FILE_HANDLES {
            return None;
        }
        if is_forbidden_game_write(path) {
            tracing::warn!(path, "refused qagame write to executable or archive file");
            return None;
        }
        // Game logs (`g_log`) open in append mode; pointing one at `server.cfg` (settable from a
        // community map script's `cvar` action) would turn player chat containing `;` into
        // server console commands on the next start. Mod configs are rewritten, never appended.
        if append
            && path
                .to_ascii_lowercase()
                .trim_end_matches(['.', ' '])
                .ends_with(".cfg")
        {
            tracing::warn!(path, "refused qagame append to a config file");
            return None;
        }
        let disk_path = self.resolve_home_file_path(path)?;
        if let Some(parent) = disk_path.parent()
            && let Err(err) = fs::create_dir_all(parent)
        {
            tracing::warn!(path = %disk_path.display(), %err, "failed to create parent dirs for qagame write");
            return None;
        }
        let mut opts = OpenOptions::new();
        opts.create(true).write(true);
        if append {
            opts.append(true);
        } else {
            opts.truncate(true);
        }
        let file = match opts.open(&disk_path) {
            Ok(f) => f,
            Err(err) => {
                tracing::warn!(path = %disk_path.display(), %err, "failed to open qagame file for write");
                return None;
            }
        };
        let handle = self.alloc_file_handle()?;
        // Offload `FS_APPEND_SYNC` (e.g. `g_logSync 1` game logs) onto a bounded background writer
        // thread so disk flushes never stall the simulation tick thread.
        if append && sync {
            let initial_len = file.metadata().map_or(0, |m| m.len());
            if self.async_log_writer.is_none() {
                self.async_log_writer = AsyncAppendLogWriter::spawn();
            }
            if let Some(ref writer) = self.async_log_writer {
                match writer.open(handle, file) {
                    Ok(()) => {
                        self.open_files.insert(
                            handle,
                            OpenGameFile::AsyncAppendSync {
                                bytes_written: initial_len,
                            },
                        );
                        return Some(handle);
                    }
                    Err(returned_file) => {
                        self.open_files.insert(
                            handle,
                            OpenGameFile::Write {
                                file: returned_file,
                                sync,
                            },
                        );
                        return Some(handle);
                    }
                }
            }
        }
        self.open_files
            .insert(handle, OpenGameFile::Write { file, sync });
        Some(handle)
    }

    pub(super) fn fs_read_impl(&mut self, handle: i32, len: usize) -> Vec<u8> {
        let Some(OpenGameFile::Read { data, cursor }) = self.open_files.get_mut(&handle) else {
            return Vec::new();
        };
        let remaining = data.len().saturating_sub(*cursor);
        let take = remaining.min(len);
        let start = *cursor;
        *cursor += take;
        data[start..start + take].to_vec()
    }

    pub(super) fn fs_write_impl(&mut self, handle: i32, data: &[u8]) -> usize {
        match self.open_files.get_mut(&handle) {
            Some(OpenGameFile::Write { file, sync }) => {
                if let Err(err) = file.write_all(data) {
                    tracing::warn!(handle, %err, "qagame G_FS_WRITE failed");
                    return 0;
                }
                if *sync {
                    let _ = file.flush();
                }
                data.len()
            }
            Some(OpenGameFile::AsyncAppendSync { bytes_written }) => {
                if let Some(ref writer) = self.async_log_writer {
                    writer.try_write(handle, data);
                    *bytes_written = bytes_written.saturating_add(data.len() as u64);
                    data.len()
                } else {
                    0
                }
            }
            _ => 0,
        }
    }

    pub(super) fn fs_rename_impl(&mut self, from: &str, to: &str) -> bool {
        if is_forbidden_game_write(from) || is_forbidden_game_write(to) {
            tracing::warn!(
                from,
                to,
                "refused qagame rename of executable or archive file"
            );
            return false;
        }
        let Some(from_path) = self.resolve_home_file_path(from) else {
            return false;
        };
        let Some(to_path) = self.resolve_home_file_path(to) else {
            return false;
        };
        if let Some(parent) = to_path.parent()
            && let Err(err) = fs::create_dir_all(parent)
        {
            tracing::warn!(path = %to_path.display(), %err, "failed to create parent dirs for qagame rename");
            return false;
        }
        if let Err(err) = fs::rename(&from_path, &to_path) {
            tracing::warn!(
                from = %from_path.display(),
                to = %to_path.display(),
                %err,
                "qagame G_FS_RENAME failed"
            );
            return false;
        }
        true
    }

    pub(super) fn fs_seek_impl(&mut self, handle: i32, offset: i64, origin: i32) -> i32 {
        let Some(entry) = self.open_files.get_mut(&handle) else {
            return -1;
        };
        match entry {
            OpenGameFile::Read { data, cursor } => {
                let base = match origin {
                    0 => *cursor as i64,    // FS_SEEK_CUR
                    1 => data.len() as i64, // FS_SEEK_END
                    2 => 0,                 // FS_SEEK_SET
                    _ => return -1,
                };
                let Some(target) = base.checked_add(offset) else {
                    return -1;
                };
                if target < 0 || target as usize > data.len() {
                    return -1;
                }
                *cursor = target as usize;
                0
            }
            OpenGameFile::Write { file, .. } => {
                let pos = match origin {
                    0 => SeekFrom::Current(offset),
                    1 => SeekFrom::End(offset),
                    2 => {
                        let Ok(u) = u64::try_from(offset) else {
                            return -1;
                        };
                        SeekFrom::Start(u)
                    }
                    _ => return -1,
                };
                if file.seek(pos).is_ok() { 0 } else { -1 }
            }
            OpenGameFile::AsyncAppendSync { .. } => -1,
        }
    }

    pub(super) fn fs_tell_impl(&mut self, handle: i32) -> i32 {
        let Some(entry) = self.open_files.get_mut(&handle) else {
            return -1;
        };
        match entry {
            OpenGameFile::Read { cursor, .. } => i32::try_from(*cursor).unwrap_or(-1),
            OpenGameFile::Write { file, .. } => file
                .stream_position()
                .ok()
                .and_then(|pos| i32::try_from(pos).ok())
                .unwrap_or(-1),
            OpenGameFile::AsyncAppendSync { bytes_written } => {
                i32::try_from(*bytes_written).unwrap_or(-1)
            }
        }
    }

    pub(super) fn fs_close_impl(&mut self, handle: i32) {
        match self.open_files.remove(&handle) {
            Some(OpenGameFile::Write { mut file, .. }) => {
                let _ = file.flush();
            }
            Some(OpenGameFile::AsyncAppendSync { .. }) => {
                if let Some(ref writer) = self.async_log_writer {
                    writer.close(handle);
                }
            }
            _ => {}
        }
    }
}

/// `FS_CheckFilenameIsNotAllowed`: `true` for paths a game module must never create or rename.
///
/// The writable `fs_homepath/<fs_game>` folder is also where `discover_qagame_library` looks
/// for the native module first and where `.pk3`s mount from, so a module (or a Lua script or
/// community map script driving it) writing `qagame.mp.x86_64.so` or a `.pk3` there would
/// plant native code or untrusted content that loads on the next start.
#[must_use]
pub(in crate::server) fn is_forbidden_game_write(path: &str) -> bool {
    const FORBIDDEN_EXTENSIONS: &[&str] = &[
        ".so", ".dll", ".dylib", ".bundle", ".exe", ".qvm", ".pk3", ".bat", ".cmd", ".sh",
    ];
    path.to_ascii_lowercase().split(['/', '\\']).any(|segment| {
        let segment = segment.trim_end_matches(['.', ' ']);
        ["qagame.mp.", "qagame_mp_", "qagame_mac"]
            .iter()
            .any(|module| segment.starts_with(module))
            || FORBIDDEN_EXTENSIONS
                .iter()
                .any(|ext| segment.ends_with(ext))
            || segment.contains(".so.")
    })
}

#[cfg(test)]
mod forbidden_write_tests {
    use super::is_forbidden_game_write;

    #[test]
    fn game_modules_cannot_plant_native_code_or_paks() {
        for path in [
            "qagame.mp.x86_64.so",
            "QAGAME_MP_X64.DLL",
            "qagame_mac.bundle/Contents/MacOS/qagame_mac",
            "lua/evil.so",
            "x.so.1",
            "zz_map.pk3",
            "run.exe.",
            "sub\\dir\\x.dll",
        ] {
            assert!(is_forbidden_game_write(path), "{path}");
        }
        for path in [
            "etconsole.log",
            "qagame.log",
            "shrubbot.cfg",
            "stats/match.json",
        ] {
            assert!(!is_forbidden_game_write(path), "{path}");
        }
    }
}
