use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use etgold_bsp::EgwManifest;
use etgold_models::TagFile;
use etgold_net::ETGOLD_CLIENT_VERSION;
use etgold_vfs::read_pk3_archive_entry;

use super::ASYNC_APPEND_CHANNEL_CAPACITY;
use crate::config::ServerConfig;
use crate::game_abi::qagame_library_candidates;

/// Command dispatched to the background `FS_APPEND_SYNC` file-append worker thread.
enum AsyncAppendCmd {
    Open {
        handle: i32,
        file: File,
    },
    Write {
        handle: i32,
        data: Vec<u8>,
    },
    Close {
        handle: i32,
    },
    #[cfg(test)]
    FlushAll(mpsc::SyncSender<()>),
    Shutdown,
}

/// Non-blocking bounded-channel background writer offloading `FS_APPEND_SYNC` `qagame` log appends
/// off the simulation tick thread, flushed cleanly on shutdown / [`Drop`].
pub(super) struct AsyncAppendLogWriter {
    tx: mpsc::SyncSender<AsyncAppendCmd>,
    handle: Option<thread::JoinHandle<()>>,
}

impl std::fmt::Debug for AsyncAppendLogWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AsyncAppendLogWriter")
            .field("running", &self.handle.is_some())
            .finish()
    }
}

impl AsyncAppendLogWriter {
    pub(super) fn spawn() -> Option<Self> {
        let (tx, rx) = mpsc::sync_channel::<AsyncAppendCmd>(ASYNC_APPEND_CHANNEL_CAPACITY);
        let handle = thread::Builder::new()
            .name("etgold-fs-append".to_owned())
            .spawn(move || run_async_append_worker(rx))
            .ok()?;
        Some(Self {
            tx,
            handle: Some(handle),
        })
    }

    pub(super) fn open(&self, handle: i32, file: File) -> Result<(), File> {
        match self.tx.send(AsyncAppendCmd::Open { handle, file }) {
            Ok(()) => Ok(()),
            Err(mpsc::SendError(AsyncAppendCmd::Open { file, .. })) => Err(file),
            Err(_) => unreachable!("send error carries the original Open command"),
        }
    }

    pub(super) fn try_write(&self, handle: i32, data: &[u8]) {
        if let Err(err) = self.tx.try_send(AsyncAppendCmd::Write {
            handle,
            data: data.to_vec(),
        }) {
            tracing::debug!(handle, %err, "dropped async FS_APPEND_SYNC chunk under disk pressure");
        }
    }

    pub(super) fn close(&self, handle: i32) {
        let _ = self.tx.send(AsyncAppendCmd::Close { handle });
    }

    #[cfg(test)]
    pub(super) fn flush_all(&self) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.send(AsyncAppendCmd::FlushAll(ack_tx)).is_ok() {
            let _ = ack_rx.recv();
        }
    }

    pub(super) fn shutdown(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = self.tx.send(AsyncAppendCmd::Shutdown);
            let _ = handle.join();
        }
    }
}

impl Drop for AsyncAppendLogWriter {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn run_async_append_worker(rx: mpsc::Receiver<AsyncAppendCmd>) {
    let mut files: HashMap<i32, File> = HashMap::new();
    while let Ok(cmd) = rx.recv() {
        match cmd {
            AsyncAppendCmd::Open { handle, file } => {
                files.insert(handle, file);
            }
            AsyncAppendCmd::Write { handle, data } => {
                if let Some(file) = files.get_mut(&handle) {
                    let _ = file.write_all(&data);
                    let _ = file.flush();
                }
            }
            AsyncAppendCmd::Close { handle } => {
                if let Some(mut file) = files.remove(&handle) {
                    let _ = file.flush();
                }
            }
            #[cfg(test)]
            AsyncAppendCmd::FlushAll(ack) => {
                for file in files.values_mut() {
                    let _ = file.flush();
                }
                let _ = ack.send(());
            }
            AsyncAppendCmd::Shutdown => {
                for (_, mut file) in files.drain() {
                    let _ = file.flush();
                }
                break;
            }
        }
    }
    for (_, mut file) in files.drain() {
        let _ = file.flush();
    }
}
pub(super) enum OpenGameFile {
    Read { data: Vec<u8>, cursor: usize },
    Write { file: File, sync: bool },
    AsyncAppendSync { bytes_written: u64 },
}

/// Maximum number of `.tag` files loaded concurrently by a game module (`MAX_TAG_FILES`).
pub(super) const MAX_TAG_FILES: usize = 128;
/// Maximum number of tags accepted from a single `.tag` file.
const MAX_TAGS_PER_FILE: usize = 256;

/// One parsed `md3Tag_t` entry from a W:ET `.tag` file (`TAG1` / `TAG3`).
#[derive(Debug, Clone)]
pub(super) struct LoadedTag {
    pub(super) name: String,
    pub(super) origin: [f32; 3],
    pub(super) axis: [[f32; 3]; 3],
}

/// Cached `.tag` file registered via `G_REGISTERTAG`.
#[derive(Debug, Clone)]
pub(super) struct LoadedTagFile {
    pub(super) filename: String,
    pub(super) tags: Vec<LoadedTag>,
}

pub(super) fn parse_tag_file(bytes: &[u8]) -> Option<Vec<LoadedTag>> {
    let parsed = TagFile::from_bytes(bytes).ok()?;
    let tags = parsed
        .tags
        .into_iter()
        .take(MAX_TAGS_PER_FILE)
        .map(|tag| LoadedTag {
            name: tag.name,
            origin: tag.origin.to_array(),
            axis: tag.axis.to_cols_array_2d(),
        })
        .collect();
    Some(tags)
}

/// Cached sound duration entry registered via `G_REGISTERSOUND`.
#[derive(Debug, Clone)]
pub(super) struct RegisteredSound {
    pub(super) name: String,
    pub(super) length_ms: i32,
}

/// Parse a RIFF/WAVE PCM or IEEE-float file header and return playback duration in milliseconds.
///
/// Untrusted or truncated inputs return `None` without panicking or dividing by zero.
pub(super) fn parse_wav_duration_ms(bytes: &[u8]) -> Option<i32> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return None;
    }

    let mut pos = 12usize;
    let mut byte_rate = 0u32;
    let mut sample_rate = 0u32;
    let mut channels = 0u16;
    let mut bits_per_sample = 0u16;
    let mut data_bytes: Option<u64> = None;

    while let Some(header_end) = pos.checked_add(8)
        && header_end <= bytes.len()
    {
        let chunk_id = &bytes[pos..pos + 4];
        let chunk_size = u32::from_le_bytes(bytes[pos + 4..header_end].try_into().ok()?) as usize;
        let data_start = header_end;
        let avail = bytes.len().saturating_sub(data_start);

        if chunk_id == b"fmt " && chunk_size >= 16 && avail >= 16 {
            let audio_format =
                u16::from_le_bytes(bytes[data_start..data_start + 2].try_into().ok()?);
            // Accept PCM (1) and IEEE float (3).
            if audio_format == 1 || audio_format == 3 {
                channels =
                    u16::from_le_bytes(bytes[data_start + 2..data_start + 4].try_into().ok()?);
                sample_rate =
                    u32::from_le_bytes(bytes[data_start + 4..data_start + 8].try_into().ok()?);
                byte_rate =
                    u32::from_le_bytes(bytes[data_start + 8..data_start + 12].try_into().ok()?);
                bits_per_sample =
                    u16::from_le_bytes(bytes[data_start + 14..data_start + 16].try_into().ok()?);
            }
        } else if chunk_id == b"data" {
            data_bytes = Some(chunk_size.min(avail) as u64);
        }

        if data_bytes.is_some() && (byte_rate > 0 || sample_rate > 0) {
            break;
        }
        let pad = chunk_size & 1;
        pos = data_start.checked_add(chunk_size)?.checked_add(pad)?;
    }

    let payload_bytes = data_bytes?;
    let bytes_per_sec = if byte_rate > 0 {
        u64::from(byte_rate)
    } else {
        u64::from(sample_rate)
            .checked_mul(u64::from(channels))?
            .checked_mul(u64::from(bits_per_sample / 8))?
    };
    if bytes_per_sec == 0 {
        return None;
    }
    let duration_ms = payload_bytes.saturating_mul(1000) / bytes_per_sec;
    Some(duration_ms.min(i32::MAX as u64) as i32)
}

/// Consistent platform-aware server `version` string across cvars, `CS_SERVERINFO`, and
/// `infoResponse`.
pub(super) fn server_version_string() -> String {
    format!(
        "ET Legacy v2.83.2 {}-{} ETGold/{ETGOLD_CLIENT_VERSION}",
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

/// Official engine binary archives that may supply an extracted native `qagame` library, in
/// search order: `game`, then `fs_basegame`, then `etmain` (the same game-dir layering as the
/// VFS), each directory's `fs_homepath` copy before its `fs_basepath` copy, and archives within a
/// directory in reverse lexicographical order like W:ET pak precedence.
///
/// Only `etmain/mp_bin.pk3` (W:ET 2.60b) and `legacy/legacy_v<version>.pk3` (ET:Legacy) count.
/// Every other archive (community maps, `dlcache` downloads, mod data paks) is untrusted content
/// and must never be a source of native code; custom mods ship their `qagame` as a loose file,
/// which the earlier discovery steps already find.
fn trusted_qagame_paks(config: &ServerConfig, game: &str) -> Vec<PathBuf> {
    let mut game_dirs: Vec<&str> = vec![game];
    for extra in config.fs_basegame.as_deref().into_iter().chain(["etmain"]) {
        let extra = extra.trim();
        if !extra.is_empty() && !game_dirs.iter().any(|g| g.eq_ignore_ascii_case(extra)) {
            game_dirs.push(extra);
        }
    }
    let mut paks = Vec::new();
    for game_dir in game_dirs {
        for root in [&config.fs_homepath, &config.fs_basepath] {
            if root.as_os_str().is_empty() {
                continue;
            }
            let Ok(entries) = fs::read_dir(root.join(game_dir)) else {
                continue;
            };
            let mut dir_paks: Vec<(String, PathBuf)> = entries
                .filter_map(Result::ok)
                .filter(|entry| entry.file_type().is_ok_and(|ty| ty.is_file()))
                .filter_map(|entry| {
                    let name = entry.file_name().to_str()?.to_ascii_lowercase();
                    is_trusted_qagame_pak(game_dir, &name).then(|| (name, entry.path()))
                })
                .collect();
            dir_paks.sort_by(|a, b| b.0.cmp(&a.0));
            paks.extend(dir_paks.into_iter().map(|(_, path)| path));
        }
    }
    paks
}

/// `true` when the lowercase archive `lower_name` inside `game_dir` is an official engine binary
/// archive allowed to supply a native `qagame` library.
fn is_trusted_qagame_pak(game_dir: &str, lower_name: &str) -> bool {
    if game_dir.eq_ignore_ascii_case("etmain") {
        return lower_name == "mp_bin.pk3";
    }
    game_dir.eq_ignore_ascii_case("legacy")
        && lower_name
            .strip_prefix("legacy_v")
            .and_then(|rest| rest.strip_suffix(".pk3"))
            .is_some_and(|version| version.starts_with(|c: char| c.is_ascii_digit()))
}

/// Discover a native `qagame` shared library for Classic maps from `config`.
///
/// Probes all platform-specific [`qagame_library_candidates`] (including macOS `qagame_mac` and
/// `.bundle` layouts) as loose files first, then falls back to extracting a matching candidate
/// from the official binary archives ([`trusted_qagame_paks`]) into
/// `fs_homepath/<fs_game>/<candidate>` matching `Sys_LoadDll`.
///
/// Returns `(library_path, inferred_fs_game)` where `inferred_fs_game` is `Some("legacy")` when
/// `fs_game_explicit` is `false`, `config.fs_game` is still `"etmain"`, and `qagame` was found in
/// the standard ET:Legacy `legacy/` directory.
#[must_use]
pub fn discover_qagame_library(
    config: &ServerConfig,
    fs_game_explicit: bool,
) -> Option<(PathBuf, Option<String>)> {
    let candidates = qagame_library_candidates();
    let check = |root: &Path, sub: &str| -> Option<PathBuf> {
        if root.as_os_str().is_empty() || sub.trim().is_empty() {
            return None;
        }
        for rel in candidates {
            let candidate = root.join(sub).join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    };

    // 1. Active `fs_game` directory (homepath overrides basepath).
    if let Some(p) = check(&config.fs_homepath, &config.fs_game)
        .or_else(|| check(&config.fs_basepath, &config.fs_game))
    {
        return Some((p, None));
    }

    // 2. Optional `fs_basegame` layer.
    if let Some(ref basegame) = config.fs_basegame
        && let Some(p) =
            check(&config.fs_homepath, basegame).or_else(|| check(&config.fs_basepath, basegame))
    {
        return Some((p, None));
    }

    // 3. Standard ET:Legacy `legacy/` mod dir when operator did not pin `--fs-game`.
    if !fs_game_explicit
        && config.fs_game.eq_ignore_ascii_case("etmain")
        && let Some(p) =
            check(&config.fs_homepath, "legacy").or_else(|| check(&config.fs_basepath, "legacy"))
    {
        return Some((p, Some("legacy".to_owned())));
    }

    // 4. Stock `etmain/` fallback if `fs_game` is a custom mod without its own binary.
    if !config.fs_game.eq_ignore_ascii_case("etmain")
        && let Some(p) =
            check(&config.fs_homepath, "etmain").or_else(|| check(&config.fs_basepath, "etmain"))
    {
        return Some((p, None));
    }

    // 5. Fallback: extract a matching candidate from the official binary archives
    //    (`mp_bin.pk3`, `legacy_*.pk3`) into `fs_homepath/<fs_game>/<candidate>`.
    if config.fs_homepath.as_os_str().is_empty() {
        return None;
    }

    let mut search_games: Vec<(&str, Option<String>)> = vec![(&config.fs_game, None)];
    if !fs_game_explicit
        && config.fs_game.eq_ignore_ascii_case("etmain")
        && (config.fs_homepath.join("legacy").is_dir()
            || config.fs_basepath.join("legacy").is_dir())
    {
        search_games.push(("legacy", Some("legacy".to_owned())));
    }

    for (target_game, inferred) in search_games {
        let trimmed_game = target_game.trim();
        let mut game_comps = Path::new(trimmed_game).components();
        if !matches!(
            (game_comps.next(), game_comps.next()),
            (Some(Component::Normal(_)), None)
        ) {
            continue;
        }
        // Only official engine binary archives may supply native code. A layered VFS read would
        // take whichever mounted pak wins precedence, so any community map pak sorting above
        // `mp_bin.pk3` (or a `dlcache` download) could plant its own `qagame` library.
        let trusted_paks = trusted_qagame_paks(config, trimmed_game);
        for &rel in candidates {
            let rel_path = Path::new(rel);
            if !rel_path
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
            {
                continue;
            }
            let Some(bytes) = trusted_paks.iter().find_map(|pak| {
                read_pk3_archive_entry(pak, rel)
                    .ok()
                    .flatten()
                    .filter(|bytes| !bytes.is_empty())
            }) else {
                continue;
            };
            let dest = config.fs_homepath.join(trimmed_game).join(rel_path);
            if let Some(parent) = dest.parent()
                && fs::create_dir_all(parent).is_err()
            {
                continue;
            }
            let tmp_name = format!(
                ".{}.tmp.{}.{:x}",
                dest.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("qagame"),
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_nanos())
            );
            let tmp_path = dest.with_file_name(tmp_name);
            let write_res = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&tmp_path)
                .and_then(|mut file| std::io::Write::write_all(&mut file, &bytes));
            if write_res.is_err() {
                let _ = fs::remove_file(&tmp_path);
                continue;
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o755));
            }
            if fs::rename(&tmp_path, &dest).is_err() {
                let _ = fs::remove_file(&tmp_path);
                continue;
            }
            tracing::info!(
                candidate = rel,
                dest = %dest.display(),
                "extracted qagame library from .pk3 archive"
            );
            return Some((dest, inferred));
        }
    }

    None
}

/// Pair of game hosts owned by [`DedicatedServer`], selected automatically per loaded map.
/// Split RCON output text into chunks of at most `max_bytes` UTF-8 bytes so every OOB `print\n`
/// UDP datagram stays `<= 1300` bytes (`SV_FlushRedirect`).
pub(super) fn chunk_rcon_output(text: &str, max_bytes: usize) -> Vec<&str> {
    if text.is_empty() || max_bytes == 0 {
        return vec![""];
    }
    let mut chunks = Vec::new();
    let mut start = 0usize;
    while start < text.len() {
        let remaining = text.len() - start;
        if remaining <= max_bytes {
            chunks.push(&text[start..]);
            break;
        }
        let mut end = start + max_bytes;
        while end > start && !text.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            end = text[start..]
                .chars()
                .next()
                .map_or(text.len(), |c| start + c.len_utf8());
        } else if let Some(nl) = text[start..end].rfind('\n')
            && nl > 0
        {
            // Prefer splitting on a newline boundary so RCON lines are not broken mid-row.
            end = start + nl + 1;
        }
        chunks.push(&text[start..end]);
        start = end;
    }
    chunks
}
pub(super) fn ext_matches_ci(ext_opt: Option<&str>, target: &str) -> bool {
    ext_opt.is_none()
        || ext_opt.is_some_and(|e| {
            e.trim()
                .trim_start_matches('.')
                .eq_ignore_ascii_case(target)
        })
}

/// Strip a leading `"<norm_dir>/"` prefix so `G_FS_GETFILELIST` returns filenames relative to
/// `dir` (matching id Tech 3 `FS_GetFileList`).
pub(super) fn strip_dir_prefix<'a>(path: &'a str, norm_dir: &str) -> &'a str {
    if norm_dir.is_empty() {
        return path;
    }
    path.strip_prefix(norm_dir)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(path)
}

/// Extract `<stem>` from a direct single-segment path like `"maps/<stem>.bsp"` or
/// `"scripts/<stem>.arena"`.
pub(super) fn direct_stem<'a>(
    normalized_path: &'a str,
    dir_prefix: &str,
    ext_suffix: &str,
) -> Option<&'a str> {
    let rest = normalized_path.strip_prefix(dir_prefix)?;
    if rest.contains('/') {
        return None;
    }
    rest.strip_suffix(ext_suffix).filter(|s| !s.is_empty())
}

/// Strip an unquoted `// ...` comment from a `.cfg` line.
pub(super) fn strip_cfg_line_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut in_quotes = false;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            in_quotes = !in_quotes;
        } else if !in_quotes && bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

/// Read only the matching arena block. A briefing or a neighbouring map's settings
/// must never supply the timer. Bound token allocation for community scripts.
pub(super) fn arena_timelimit_minutes(bytes: &[u8], stem: &str) -> Option<i32> {
    if bytes.len() > 64 * 1024 {
        return None;
    }
    let text = etgold_vfs::decode_et_text(bytes);
    let tokens = crate::world::tokenize_entity_string(&text);
    let mut tokens = tokens.iter().map(String::as_str);
    while tokens.next()? == "{" {
        let mut matches_map = false;
        let mut minutes = None;
        loop {
            let key = tokens.next()?;
            if key == "}" {
                break;
            }
            let value = tokens.next()?;
            if key.eq_ignore_ascii_case("map") {
                matches_map = value.eq_ignore_ascii_case(stem);
            } else if key.eq_ignore_ascii_case("timelimit") {
                minutes = value
                    .parse::<i32>()
                    .ok()
                    .filter(|n| (1..=i32::MAX / 60_000).contains(n));
            }
        }
        if matches_map {
            return minutes;
        }
    }
    None
}

/// Build a fallback W:ET / ET:Legacy `.arena` definition for an ETGold World (`.egw`) map whose
/// archive did not bundle a `scripts/<stem>.arena` file, so `qagame`'s `GT_WOLF_MAPVOTE` includes
/// it automatically.
pub(super) fn synthesize_egw_arena(stem: &str, egw_bytes: &[u8]) -> String {
    let title = extract_egw_display_title(egw_bytes).unwrap_or_else(|| title_case_stem(stem));
    let safe_title: String = title
        .chars()
        .filter(|c| !matches!(c, '"' | '\r' | '\n' | '\0'))
        .collect();
    format!(
        "{{\n\
         \tmap\t\t\"{stem}\"\n\
         \tlongname\t\"{safe_title}\"\n\
         \ttype\t\t\"wolfmp wolfsw wolflms\"\n\
         \ttimelimit\t20\n\
         \taxisRespawnTime\t15\n\
         \talliedRespawnTime\t15\n\
         \tbriefing\t\"ETGold large-scale world map ({safe_title}).\"\n\
         \tmapposition_x\t500\n\
         \tmapposition_y\t500\n\
         }}\n"
    )
}

pub(super) fn extract_egw_display_title(egw_bytes: &[u8]) -> Option<String> {
    let text = etgold_vfs::decode_et_text(egw_bytes);
    let manifest = EgwManifest::parse(&text).ok()?;
    let tokens = crate::world::tokenize_entity_string(&manifest.entity_string);
    let mut i = 0usize;
    while i + 1 < tokens.len() {
        if tokens[i].eq_ignore_ascii_case("message") {
            let msg = tokens[i + 1].trim();
            if !msg.is_empty() {
                return Some(msg.to_owned());
            }
        }
        i += 1;
    }
    None
}

fn title_case_stem(stem: &str) -> String {
    stem.split(['_', '-'])
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => {
                    let mut word = first.to_uppercase().to_string();
                    word.push_str(chars.as_str());
                    word
                }
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) fn split_console_commands(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    for ch in text.chars() {
        match ch {
            '"' => {
                in_quotes = !in_quotes;
                current.push(ch);
            }
            '\n' | '\r' => {
                in_quotes = false;
                let trimmed = current.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_owned());
                }
                current.clear();
            }
            ';' if !in_quotes => {
                let trimmed = current.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_owned());
                }
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    let trimmed = current.trim();
    if !trimmed.is_empty() {
        out.push(trimmed.to_owned());
    }
    out
}

pub(super) fn current_unix_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

pub(super) fn is_valid_oob_challenge(ch: &str) -> bool {
    !ch.is_empty()
        && ch.len() <= 128
        && !ch
            .bytes()
            .any(|b| matches!(b, b'\\' | b'"' | b';' | b'\r' | b'\n' | 0))
}

pub(super) fn truncate_oob_infostring(buf: &mut Vec<u8>, start: usize, max_len: usize) {
    if buf.len() <= max_len {
        return;
    }
    let limit = max_len.max(start).min(buf.len());
    let mut last_complete_end = start;
    let mut pos = start;
    while pos < limit {
        if buf[pos] != b'\\' {
            break;
        }
        let Some(val_rel) = buf[pos + 1..limit].iter().position(|&b| b == b'\\') else {
            break;
        };
        let val_start = pos + 1 + val_rel + 1;
        let next_rel = buf[val_start..limit].iter().position(|&b| b == b'\\');
        let pair_end = match next_rel {
            Some(r) => val_start + r,
            None => {
                if limit == buf.len() || buf.get(limit) == Some(&b'\\') {
                    limit
                } else {
                    break;
                }
            }
        };
        last_complete_end = pair_end;
        pos = pair_end;
    }
    buf.truncate(last_complete_end);
}

pub(super) fn bsp_entity_lump_slice(raw_bytes: &[u8]) -> Option<&[u8]> {
    if raw_bytes.len() < 16 || &raw_bytes[0..4] != b"IBSP" {
        return None;
    }
    let off = usize::try_from(i32::from_le_bytes(raw_bytes[8..12].try_into().ok()?)).ok()?;
    let len = usize::try_from(i32::from_le_bytes(raw_bytes[12..16].try_into().ok()?)).ok()?;
    let end = off.checked_add(len)?;
    raw_bytes.get(off..end)
}
