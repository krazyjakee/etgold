//! Dedicated server engine (`DedicatedServer`): UDP loop, OOB & Netchan routing, Classic/Native
//! mode gating (#50), `sv_pure` verification, pk3 downloads, RCON, master heartbeats, and game
//! module hosting (#49).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

use etgold_bsp::{BspMap, EgwHeightfieldTileData, EgwManifest};
use etgold_cvar::{BigInfoString, CmdArgs, Cvar, CvarFlags, CvarRegistry, InfoString};
use etgold_net::{
    CS_SYSTEMINFO, DownloadMessage, ETGOLD_CLIENT_VERSION, ETGOLD_PROFILE_KEY, EtGoldServerMode,
    MAX_PACKETLEN, PROTOCOL_VERSION, ProtocolProfile, SNAPFLAG_NOT_ACTIVE, SNAPFLAG_SERVERCOUNT,
    ServerOobRequest, Snapshot, StatusPlayer, UdpTransport, UdpTransportConfig, UserCmd,
    build_challenge_response, build_connect_response, build_info_response, build_oob_error_dialog,
    build_oob_print_reply, build_status_response, is_oob_packet, parse_client_message,
    parse_server_oob_packet, parse_userinfo_etgold, set_etgold_server_info,
};
use etgold_physics::{
    CollisionWorld, EgwCollisionWorld, EgwHeightfieldData, IbspCollisionWorld, LinkedEntity,
    MAX_MAP_AREA_BYTES, TraceResult,
};
use etgold_vfs::{Vfs, VfsConfig, normalize_vfs_dir, normalize_vfs_path};
use glam::Vec3;

use crate::anticheat::{AdminReviewState, RollingDemoBuffer, ServerDemoFrame, SuspicionTracker};
use crate::challenge::ChallengeTable;
use crate::client::{ClientSlotState, ServerClient};
use crate::config::{
    CLASSIC_MAX_CLIENTS, CLASSIC_MAX_GENTITIES, MapDescriptor, NATIVE_MAX_CLIENTS,
    NATIVE_MAX_GENTITIES, ServerConfig, check_mixed_map_rotation, validate_etgold_required_message,
};
use crate::error::ServerError;
use crate::fingerprint::FingerprintStore;
use crate::game_abi::{
    BuiltinClassicGameHost, GameEngineBridge, GameHost, NativeGameHost, SVF_BROADCAST,
    SVF_CLIENTMASK, SVF_NOCLIENT, SVF_NOTSINGLECLIENT, SVF_SINGLECLIENT, SnapshotEntityEntry,
    game_import, qagame_library_candidates,
};
use crate::master::{MasterManager, OobQueryLimiter, RconGuard, RconVerdict};
use crate::pure::{ClientDownload, PureManifest, PureVerifyResult, WwwdlAction};
use crate::timing::{CommandTimingVerdict, NATIVE_PMOVE_MSEC, NATIVE_SV_FPS};
use crate::vehicles::NativeVehicleGameHost;
use crate::world::ServerWorld;

/// Upper bound on UDP datagrams processed per [`DedicatedServer::poll_network`] call so a flood
/// cannot starve simulation frames.
pub const MAX_DATAGRAMS_PER_FRAME: usize = 2048;
/// Maximum number of entities included in a Classic Protocol 84 snapshot (`MAX_SNAPSHOT_ENTITIES`).
pub const MAX_SNAPSHOT_ENTITIES: usize = 256;
/// Maximum open file handles held concurrently by a game module (`MAX_FILE_HANDLES`).
const MAX_GAME_FILE_HANDLES: usize = 64;
/// Maximum sound samples cached via `G_REGISTERSOUND` per map.
const MAX_REGISTERED_SOUNDS: usize = 512;
/// Maximum nested `vstr` expansion depth before aborting to prevent infinite loops (#67).
const MAX_VSTR_DEPTH: usize = 16;
/// Maximum text payload bytes per OOB `print\n` RCON reply chunk (`4 + 6 + 1290 = 1300` bytes).
const MAX_RCON_CHUNK_BYTES: usize = 1290;
/// Defensive byte cap on captured `G_PRINT` output during a single RCON invocation.
const MAX_RCON_REDIRECT_BYTES: usize = 65_536;
/// Minimum interval between broadcasting a client's `userinfo` changes to `qagame` (#66).
const USERINFO_MIN_INTERVAL: Duration = Duration::from_secs(1);
/// Minimum interval between chat (`say`/`say_team`/`say_buddy`) commands per client (#66).
const SAY_MIN_INTERVAL: Duration = Duration::from_millis(250);
/// Minimum interval between retransmitting full `svc_gamestate` payloads on stale `server_id` (#66).
const GAMESTATE_RESEND_INTERVAL: Duration = Duration::from_secs(1);

/// Active file handle opened by the game module via `G_FS_FOPEN_FILE`.
#[derive(Debug)]
enum OpenGameFile {
    Read { data: Vec<u8>, cursor: usize },
    Write { file: File, sync: bool },
}

/// Maximum number of `.tag` files loaded concurrently by a game module (`MAX_TAG_FILES`).
const MAX_TAG_FILES: usize = 128;
/// Maximum number of tags accepted from a single `.tag` file.
const MAX_TAGS_PER_FILE: usize = 256;

/// One parsed `md3Tag_t` entry from a W:ET `TAG3` `.tag` file.
#[derive(Debug, Clone)]
struct LoadedTag {
    name: String,
    origin: [f32; 3],
    axis: [[f32; 3]; 3],
}

/// Cached `.tag` file registered via `G_REGISTERTAG`.
#[derive(Debug, Clone)]
struct LoadedTagFile {
    filename: String,
    tags: Vec<LoadedTag>,
}

fn parse_tag_file(bytes: &[u8]) -> Option<Vec<LoadedTag>> {
    // `tagHeader_t`: 4-byte ident ("TAG3"), i32 version (1), i32 numTags, i32 ofsEnd.
    if bytes.len() < 16 || &bytes[0..4] != b"TAG3" {
        return None;
    }
    let version = i32::from_le_bytes(bytes[4..8].try_into().ok()?);
    let num_tags = i32::from_le_bytes(bytes[8..12].try_into().ok()?);
    if version != 1 || num_tags < 0 {
        return None;
    }
    let count = usize::try_from(num_tags).ok()?.min(MAX_TAGS_PER_FILE);
    let required = 16usize.checked_add(count.checked_mul(112)?)?;
    if bytes.len() < required {
        return None;
    }

    let mut tags = Vec::with_capacity(count);
    for i in 0..count {
        let base = 16 + i * 112;
        let name_raw = &bytes[base..base + 64];
        let name_end = name_raw.iter().position(|&b| b == 0).unwrap_or(64);
        let name = String::from_utf8_lossy(&name_raw[..name_end]).into_owned();
        let read_f32 = |off: usize| -> f32 {
            f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
        };
        let origin = [
            read_f32(base + 64),
            read_f32(base + 68),
            read_f32(base + 72),
        ];
        let axis = [
            [
                read_f32(base + 76),
                read_f32(base + 80),
                read_f32(base + 84),
            ],
            [
                read_f32(base + 88),
                read_f32(base + 92),
                read_f32(base + 96),
            ],
            [
                read_f32(base + 100),
                read_f32(base + 104),
                read_f32(base + 108),
            ],
        ];
        tags.push(LoadedTag { name, origin, axis });
    }
    Some(tags)
}

/// Cached sound duration entry registered via `G_REGISTERSOUND`.
#[derive(Debug, Clone)]
struct RegisteredSound {
    name: String,
    length_ms: i32,
}

/// Parse a RIFF/WAVE PCM or IEEE-float file header and return playback duration in milliseconds.
///
/// Untrusted or truncated inputs return `None` without panicking or dividing by zero (#68).
fn parse_wav_duration_ms(bytes: &[u8]) -> Option<i32> {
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
/// `infoResponse` (#69).
fn server_version_string() -> String {
    format!(
        "ET Legacy v2.83.2 {}-{} ETGold/{ETGOLD_CLIENT_VERSION}",
        std::env::consts::OS,
        std::env::consts::ARCH
    )
}

/// Discover a native `qagame` shared library for Classic maps from `config`.
///
/// Probes all platform-specific [`qagame_library_candidates`] (including macOS `qagame_mac` and
/// `.bundle` layouts) as loose files first, then falls back to extracting a matching candidate
/// from mounted `.pk3` archives into `fs_homepath/<fs_game>/<candidate>` matching `Sys_LoadDll`
/// (#68).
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

    // 5. Fallback: extract a matching candidate from mounted `.pk3` archives (e.g. `mp_bin.pk3`,
    //    `legacy_*.pk3`) into `fs_homepath/<fs_game>/<candidate>` (#68).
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
        let vfs_cfg = VfsConfig {
            base_path: config.fs_basepath.clone(),
            home_path: config.fs_homepath.clone(),
            fs_game: trimmed_game.to_owned(),
            fs_basegame: config.fs_basegame.clone(),
        };
        let Ok(vfs) = Vfs::mount(vfs_cfg) else {
            continue;
        };
        for &rel in candidates {
            let rel_path = Path::new(rel);
            if !rel_path
                .components()
                .all(|c| matches!(c, Component::Normal(_)))
            {
                continue;
            }
            let Ok(bytes) = vfs
                .read_bytes(rel)
                .or_else(|_| vfs.read_discoverable_bytes(rel))
            else {
                continue;
            };
            if bytes.is_empty() {
                continue;
            }
            let dest = config.fs_homepath.join(trimmed_game).join(rel_path);
            if let Some(parent) = dest.parent()
                && fs::create_dir_all(parent).is_err()
            {
                continue;
            }
            let tmp_name = format!(
                ".{}.tmp.{}",
                dest.file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("qagame"),
                std::process::id()
            );
            let tmp_path = dest.with_file_name(tmp_name);
            if fs::write(&tmp_path, &bytes).is_err() {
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
struct GameHostPair {
    classic: Box<dyn GameHost>,
    native: Box<dyn GameHost>,
    active: EtGoldServerMode,
}

impl GameHostPair {
    fn active(&self) -> &dyn GameHost {
        match self.active {
            EtGoldServerMode::Classic => self.classic.as_ref(),
            EtGoldServerMode::Native => self.native.as_ref(),
        }
    }

    fn active_mut(&mut self) -> &mut dyn GameHost {
        match self.active {
            EtGoldServerMode::Classic => self.classic.as_mut(),
            EtGoldServerMode::Native => self.native.as_mut(),
        }
    }
}

/// Mutable server state exposed to [`GameHost`] through [`GameEngineBridge`].
struct ServerState {
    config: ServerConfig,
    cvars: CvarRegistry,
    vfs: Vfs,
    world: ServerWorld,
    clients: Vec<Option<ServerClient>>,
    pure_manifest: PureManifest,
    mode: EtGoldServerMode,
    effective_etgold_message: String,
    startup_warnings: Vec<String>,
    server_id: i32,
    snap_flag_server_bit: u8,
    checksum_feed: i32,
    level_time_ms: i32,
    started_at: Instant,
    cmd_args: CmdArgs,
    pending_console_cmds: VecDeque<String>,
    pending_drops: Vec<(usize, String)>,
    open_files: HashMap<i32, OpenGameFile>,
    next_file_handle: i32,
    tag_files: Vec<LoadedTagFile>,
    sounds: Vec<RegisteredSound>,
    vm_cvar_handles: Vec<String>,
    vm_cvar_index: HashMap<String, i32>,
    rcon_redirect: Option<String>,
    master_dirty: bool,
    fatal_game_error: Option<String>,
}

impl ServerState {
    fn home_game_dir(&self) -> Option<PathBuf> {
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

    fn resolve_home_file_path(&self, vfs_path: &str) -> Option<PathBuf> {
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

    fn active_client_count(&self) -> usize {
        self.clients
            .iter()
            .filter(|slot| {
                slot.as_ref().is_some_and(|c| {
                    matches!(
                        c.state,
                        ClientSlotState::Connected
                            | ClientSlotState::Primed
                            | ClientSlotState::Active
                    )
                })
            })
            .count()
    }

    fn effective_max_clients(&self) -> usize {
        let cap = match self.mode {
            EtGoldServerMode::Classic => CLASSIC_MAX_CLIENTS,
            EtGoldServerMode::Native => NATIVE_MAX_CLIENTS,
        };
        self.config.max_clients.clamp(1, cap)
    }

    fn build_serverinfo(&self) -> InfoString {
        let mut info = InfoString::new();
        let _ = info.set("sv_hostname", &self.config.hostname);
        let _ = info.set("mapname", &self.world.map_name);
        let _ = info.set("protocol", &PROTOCOL_VERSION.to_string());
        let _ = info.set("clients", &self.active_client_count().to_string());
        let _ = info.set("sv_maxclients", &self.effective_max_clients().to_string());
        let _ = info.set("g_gametype", &self.config.gametype.to_string());
        let _ = info.set("gamename", &self.config.fs_game);
        let _ = info.set("version", &server_version_string());
        let _ = info.set("sv_pure", if self.config.sv_pure { "1" } else { "0" });
        let _ = info.set(
            "sv_allowDownload",
            if self.config.sv_allow_download {
                "1"
            } else {
                "0"
            },
        );
        let _ = info.set(
            "g_needpass",
            if self.config.g_password.is_empty() {
                "0"
            } else {
                "1"
            },
        );
        if self.config.advertise_etgold_info {
            let _ = set_etgold_server_info(&mut info, self.mode, self.config.etgold_min_version);
        }
        // Append all live `CVAR_SERVERINFO` cvars (including mod-registered cvars like `P`,
        // `g_antilag`, `g_friendlyFire`, `timelimit`, `mod_version`, `omnibot_playing`),
        // preserving canonical casing while keeping dynamic core keys authoritative (#67).
        for cvar in self.cvars.iter() {
            if !cvar.flags().contains(CvarFlags::SERVERINFO) {
                continue;
            }
            if info.contains_key(cvar.name()) {
                continue;
            }
            let _ = info.set(cvar.name(), cvar.value());
        }
        info
    }

    fn build_systeminfo(&self) -> BigInfoString {
        let mut info = BigInfoString::new();
        let _ = info.set("sv_serverid", &self.server_id.to_string());
        let sv_fps = if self.mode == EtGoldServerMode::Native {
            NATIVE_SV_FPS
        } else {
            self.config.sv_fps
        };
        let _ = info.set("sv_fps", &sv_fps.to_string());
        let _ = info.set("sv_pure", if self.config.sv_pure { "1" } else { "0" });
        let _ = info.set("fs_game", &self.config.fs_game);
        let _ = info.set("cm_optimizePatchPlanes", "0");
        if self.mode == EtGoldServerMode::Native {
            let _ = info.set(ETGOLD_PROFILE_KEY, "native");
            let _ = info.set("pmove_fixed", "1");
            let _ = info.set("pmove_msec", &NATIVE_PMOVE_MSEC.to_string());
        }
        if self.config.sv_pure && !self.pure_manifest.paks.is_empty() {
            let _ = info.set("sv_paks", &self.pure_manifest.sv_paks_string());
            let _ = info.set("sv_pakNames", &self.pure_manifest.sv_pak_names_string());
        }
        if !self.pure_manifest.referenced_paks.is_empty() {
            let _ = info.set(
                "sv_referencedPaks",
                &self.pure_manifest.sv_referenced_paks_string(),
            );
            let _ = info.set(
                "sv_referencedPakNames",
                &self.pure_manifest.sv_referenced_pak_names_string(),
            );
        }
        for cvar in self.cvars.iter() {
            if !cvar.flags().contains(CvarFlags::SYSTEMINFO) {
                continue;
            }
            if info.contains_key(cvar.name()) {
                continue;
            }
            let _ = info.set(cvar.name(), cvar.value());
        }
        info
    }

    fn sync_info_configstrings(&mut self) {
        let serverinfo = self.build_serverinfo().to_wire_string();
        let systeminfo = self.build_systeminfo().to_wire_string();
        self.world.set_configstring(0, &serverinfo);
        self.world.set_configstring(CS_SYSTEMINFO, &systeminfo);
    }

    fn sync_and_broadcast_info_configstrings(&mut self, flags: CvarFlags) {
        if flags.contains(CvarFlags::SERVERINFO) {
            let serverinfo = self.build_serverinfo().to_wire_string();
            self.set_configstring(0, &serverinfo);
        }
        if flags.contains(CvarFlags::SYSTEMINFO) {
            let systeminfo = self.build_systeminfo().to_wire_string();
            self.set_configstring(CS_SYSTEMINFO, &systeminfo);
        }
    }

    fn sync_config_from_cvar(&mut self, name: &str, value: &str) {
        if sync_server_config_cvar(&mut self.config, name, value) {
            self.master_dirty = true;
        }
        if name.eq_ignore_ascii_case("g_password") {
            let needpass = if self.config.g_password.is_empty() {
                "0"
            } else {
                "1"
            };
            let _ = self.cvars.force_set("g_needpass", needpass);
            self.sync_and_broadcast_info_configstrings(CvarFlags::SERVERINFO);
        } else if name.eq_ignore_ascii_case("sv_maxRate") {
            let sv_max_rate = self.config.sv_max_rate;
            for client in self.clients.iter_mut().flatten() {
                client.update_rate_from_userinfo(sv_max_rate);
            }
        } else if name.eq_ignore_ascii_case("sv_etgoldRequiredMessage") {
            let (msg, warn) = validate_etgold_required_message(Some(value));
            if let Some(w) = warn {
                tracing::warn!("{w}");
            }
            self.effective_etgold_message = msg;
        }
    }

    fn build_info_response_info(&self, challenge: Option<&str>) -> InfoString {
        let mut info = InfoString::new();
        if let Some(ch) = challenge {
            let _ = info.set("challenge", ch);
        }
        let active_clients = self.active_client_count();
        let _ = info.set("protocol", &PROTOCOL_VERSION.to_string());
        let _ = info.set("hostname", &self.config.hostname);
        let _ = info.set("mapname", &self.world.map_name);
        let _ = info.set("clients", &active_clients.to_string());
        let _ = info.set("g_humanplayers", &active_clients.to_string());
        let _ = info.set("sv_maxclients", &self.effective_max_clients().to_string());
        let _ = info.set(
            "sv_privateClients",
            &self.config.sv_private_clients.to_string(),
        );
        let _ = info.set(
            "g_needpass",
            if self.config.g_password.is_empty() {
                "0"
            } else {
                "1"
            },
        );
        let _ = info.set("sv_minPing", &self.config.sv_min_ping.to_string());
        let _ = info.set("sv_maxPing", &self.config.sv_max_ping.to_string());
        let _ = info.set(
            "sv_allowAnonymous",
            if self.config.sv_allow_anonymous {
                "1"
            } else {
                "0"
            },
        );
        let _ = info.set("gametype", &self.config.gametype.to_string());
        let _ = info.set("game", &self.config.fs_game);
        // ET:Legacy clients (`CL_ServerInfoPacketCheck`) refuse to connect unless the
        // `infoResponse` carries `gamename` = GAMENAME_STRING ("et"), as `SVC_Info` sends.
        let _ = info.set("gamename", "et");
        let _ = info.set("pure", if self.config.sv_pure { "1" } else { "0" });
        let _ = info.set("version", &server_version_string());
        if self.config.advertise_etgold_info {
            let _ = set_etgold_server_info(&mut info, self.mode, self.config.etgold_min_version);
        }
        info
    }

    fn status_players(&self) -> Vec<StatusPlayer> {
        self.clients
            .iter()
            .flatten()
            .filter(|c| {
                matches!(
                    c.state,
                    ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active
                )
            })
            .map(|c| StatusPlayer {
                score: c.score,
                ping: c.ping_ms,
                name: c.name().to_owned(),
            })
            .collect()
    }
}

impl GameEngineBridge for ServerState {
    fn print(&mut self, text: &str) {
        if let Some(ref mut buf) = self.rcon_redirect
            && buf.len() < MAX_RCON_REDIRECT_BYTES
        {
            let remaining = MAX_RCON_REDIRECT_BYTES - buf.len();
            if text.len() <= remaining {
                buf.push_str(text);
            } else {
                let mut end = remaining;
                while end > 0 && !text.is_char_boundary(end) {
                    end -= 1;
                }
                buf.push_str(&text[..end]);
            }
        }
        let trimmed = text.trim_end_matches(['\r', '\n']);
        if !trimmed.is_empty() {
            tracing::info!(target: "qagame", "{trimmed}");
        }
    }

    fn error(&mut self, text: &str) {
        let msg = text.trim().to_owned();
        tracing::error!(target: "qagame", error = %msg, "fatal qagame G_ERROR");
        self.fatal_game_error = Some(msg);
    }

    fn milliseconds(&self) -> i32 {
        self.started_at.elapsed().as_millis().min(i32::MAX as u128) as i32
    }

    fn cvar_register(
        &mut self,
        name: &str,
        default_value: &str,
        flags: u32,
    ) -> (i32, i32, f32, i32, String) {
        let lower = name.to_ascii_lowercase();
        let cvar_flags = CvarFlags::from_bits_truncate(flags);
        let prev_flags = self.cvars.get(name).map(Cvar::flags);
        let prev_val = self.cvars.get_str(name).map(str::to_owned);
        // Preserve canonical casing (`P` stays `P`) and let `CvarRegistry::register` merge flags,
        // update `reset_value`, and apply any latched value (#67).
        let _ = self.cvars.register(name, default_value, cvar_flags);
        let handle = if let Some(&h) = self.vm_cvar_index.get(&lower) {
            h
        } else {
            let h = (self.vm_cvar_handles.len() + 1) as i32;
            self.vm_cvar_handles.push(name.to_owned());
            self.vm_cvar_index.insert(lower, h);
            h
        };
        if let Some(cv) = self.cvars.get(name) {
            let new_flags = cv.flags();
            let mod_count = cv.modification_count() as i32;
            let fval = cv.as_f32();
            let ival = cv.as_i32();
            let sval = cv.as_str().to_owned();
            if new_flags.intersects(CvarFlags::SERVERINFO | CvarFlags::SYSTEMINFO)
                && (prev_flags != Some(new_flags) || prev_val.as_deref() != Some(sval.as_str()))
            {
                self.sync_and_broadcast_info_configstrings(new_flags);
            }
            (handle, mod_count, fval, ival, sval)
        } else {
            let f = default_value.parse::<f32>().unwrap_or(0.0);
            let i = default_value.parse::<i32>().unwrap_or(f as i32);
            (handle, 0, f, i, default_value.to_owned())
        }
    }

    fn cvar_update(&self, handle: i32) -> Option<(i32, f32, i32, String)> {
        let idx = usize::try_from(handle.checked_sub(1)?).ok()?;
        let name = self.vm_cvar_handles.get(idx)?;
        let cv = self.cvars.get(name)?;
        Some((
            cv.modification_count() as i32,
            cv.as_f32(),
            cv.as_i32(),
            cv.as_str().to_owned(),
        ))
    }

    fn cvar_set(&mut self, name: &str, value: &str) {
        let prev_val = self.cvars.get_str(name).map(str::to_owned);
        if let Ok(cv) = self.cvars.set(name, value) {
            let flags = cv.flags();
            let active_val = cv.value().to_owned();
            if prev_val.as_deref() != Some(active_val.as_str()) {
                self.sync_config_from_cvar(name, &active_val);
                if flags.intersects(CvarFlags::SERVERINFO | CvarFlags::SYSTEMINFO) {
                    self.sync_and_broadcast_info_configstrings(flags);
                }
            }
        }
    }

    fn cvar_integer(&self, name: &str) -> i32 {
        self.cvars.get_i32(name).unwrap_or(0)
    }

    fn cvar_string(&self, name: &str) -> String {
        self.cvars.get_str(name).unwrap_or_default().to_owned()
    }

    fn cvar_latched_string(&self, name: &str) -> String {
        self.cvars
            .get(name)
            .map(|c| c.latched_value().unwrap_or_else(|| c.as_str()).to_owned())
            .unwrap_or_default()
    }

    fn argc(&self) -> usize {
        self.cmd_args.argc()
    }

    fn argv(&self, index: usize) -> String {
        self.cmd_args.argv(index).to_owned()
    }

    fn send_console_command(&mut self, _exec_when: i32, text: &str) {
        for piece in split_console_commands(text) {
            if self.pending_console_cmds.len() >= 256 {
                break;
            }
            self.pending_console_cmds.push_back(piece);
        }
    }

    fn drop_client(&mut self, client_num: i32, reason: &str) {
        if let Ok(slot) = usize::try_from(client_num)
            && slot < self.clients.len()
        {
            self.pending_drops.push((slot, reason.to_owned()));
        }
    }

    fn send_server_command(&mut self, client_num: i32, text: &str) {
        if client_num < 0 {
            for (slot_idx, slot) in self.clients.iter_mut().enumerate() {
                if let Some(client) = slot.as_mut()
                    && matches!(
                        client.state,
                        ClientSlotState::Connected
                            | ClientSlotState::Primed
                            | ClientSlotState::Active
                    )
                    && let Err(reason) = client.queue_server_command(text)
                {
                    tracing::warn!(
                        client_num = slot_idx,
                        %reason,
                        "queuing client drop after server command overflow"
                    );
                    self.pending_drops.push((slot_idx, reason.to_owned()));
                }
            }
        } else if let Ok(slot_idx) = usize::try_from(client_num)
            && let Some(Some(client)) = self.clients.get_mut(slot_idx)
            && matches!(
                client.state,
                ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active
            )
            && let Err(reason) = client.queue_server_command(text)
        {
            tracing::warn!(
                client_num = slot_idx,
                %reason,
                "queuing client drop after server command overflow"
            );
            self.pending_drops.push((slot_idx, reason.to_owned()));
        }
    }

    fn set_configstring(&mut self, index: u16, value: &str) {
        if self.world.set_configstring(index, value) {
            let escaped = value.replace('"', "");
            let cmd = format!("cs {index} \"{escaped}\"");
            // `MAX_STRING_CHARS` is 1024; split oversized runtime configstrings via canonical
            // `bcs0`/`bcs1`/`bcs2` commands matching `SV_SendConfigstring` and `ServerCommandFilter`.
            const MAX_CS_CMD_BYTES: usize = 1000;
            const MAX_BCS_CHUNK_BYTES: usize = 960;
            if cmd.len() < MAX_CS_CMD_BYTES {
                self.send_server_command(-1, &cmd);
            } else {
                let mut chunks: Vec<&str> = Vec::new();
                let mut start = 0;
                while start < escaped.len() {
                    let mut end = (start + MAX_BCS_CHUNK_BYTES).min(escaped.len());
                    while end > start && !escaped.is_char_boundary(end) {
                        end -= 1;
                    }
                    if end == start {
                        // Single char larger than chunk budget (impossible here, defensive).
                        end = escaped[start..]
                            .chars()
                            .next()
                            .map_or(escaped.len(), |c| start + c.len_utf8());
                    }
                    chunks.push(&escaped[start..end]);
                    start = end;
                }
                if chunks.len() == 1 {
                    self.send_server_command(-1, &format!("bcs0 {index} \"{}\"", chunks[0]));
                    self.send_server_command(-1, &format!("bcs2 {index} \"\""));
                } else {
                    for (i, chunk) in chunks.iter().enumerate() {
                        let op = if i == 0 {
                            "bcs0"
                        } else if i + 1 == chunks.len() {
                            "bcs2"
                        } else {
                            "bcs1"
                        };
                        self.send_server_command(-1, &format!("{op} {index} \"{chunk}\""));
                    }
                }
            }
        }
    }

    fn get_configstring(&self, index: u16) -> String {
        self.world.get_configstring(index).to_owned()
    }

    fn get_userinfo(&self, client_num: i32) -> String {
        usize::try_from(client_num)
            .ok()
            .and_then(|idx| self.clients.get(idx))
            .and_then(|slot| slot.as_ref())
            .map(|c| c.userinfo.to_wire_string())
            .unwrap_or_default()
    }

    fn set_userinfo(&mut self, client_num: i32, value: &str) {
        if let Ok(idx) = usize::try_from(client_num)
            && let Some(Some(client)) = self.clients.get_mut(idx)
        {
            client.userinfo = InfoString::parse(value);
            client.etgold_info = parse_userinfo_etgold(&client.userinfo);
        }
    }

    fn get_serverinfo(&self) -> String {
        self.world.get_configstring(0).to_owned()
    }

    fn trace(
        &self,
        start: Vec3,
        end: Vec3,
        mins: Vec3,
        maxs: Vec3,
        pass_entity_num: i32,
        content_mask: u32,
        capsule: bool,
    ) -> TraceResult {
        self.world.collision().trace_world_and_entities(
            start,
            end,
            mins,
            maxs,
            pass_entity_num,
            content_mask,
            capsule,
        )
    }

    fn point_contents(&self, point: Vec3, pass_entity_num: i32) -> u32 {
        self.world
            .collision()
            .point_contents_world_and_entities(point, pass_entity_num)
    }

    fn in_pvs(&self, p1: Vec3, p2: Vec3) -> bool {
        self.world.collision().in_pvs(p1, p2)
    }

    fn in_pvs_ignore_portals(&self, p1: Vec3, p2: Vec3) -> bool {
        self.world.collision().in_pvs_ignore_portals(p1, p2)
    }

    fn adjust_area_portal_state(&mut self, area1: i32, area2: i32, open: bool) {
        self.world
            .collision_mut()
            .adjust_area_portal_state(area1, area2, open);
    }

    fn areas_connected(&self, area1: i32, area2: i32) -> bool {
        self.world.collision().areas_connected(area1, area2)
    }

    fn entities_in_box(&self, mins: Vec3, maxs: Vec3, max_count: usize) -> Vec<i32> {
        self.world
            .collision()
            .entities_in_box(mins, maxs, max_count)
    }

    fn get_usercmd(&self, client_num: i32) -> UserCmd {
        usize::try_from(client_num)
            .ok()
            .and_then(|idx| self.clients.get(idx))
            .and_then(|slot| slot.as_ref())
            .map(|c| c.last_usercmd)
            .unwrap_or_default()
    }

    fn next_entity_token(&mut self) -> Option<String> {
        self.world.next_entity_token()
    }

    fn fs_get_file_list(&self, dir: &str, ext: &str) -> Vec<String> {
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

    fn fs_open_read(&mut self, path: &str) -> Option<(i32, i32)> {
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
            } else if let Some(stem) = direct_stem(&norm, "scripts/", ".arena") {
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
            } else {
                return None;
            }
        };
        let len = i32::try_from(data.len()).ok()?;
        let handle = self.alloc_file_handle()?;
        self.open_files
            .insert(handle, OpenGameFile::Read { data, cursor: 0 });
        Some((handle, len))
    }

    fn fs_open_write(&mut self, path: &str, append: bool, sync: bool) -> Option<i32> {
        if self.open_files.len() >= MAX_GAME_FILE_HANDLES {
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
        self.open_files
            .insert(handle, OpenGameFile::Write { file, sync });
        Some(handle)
    }

    fn fs_read(&mut self, handle: i32, len: usize) -> Vec<u8> {
        let Some(OpenGameFile::Read { data, cursor }) = self.open_files.get_mut(&handle) else {
            return Vec::new();
        };
        let remaining = data.len().saturating_sub(*cursor);
        let take = remaining.min(len);
        let start = *cursor;
        *cursor += take;
        data[start..start + take].to_vec()
    }

    fn fs_write(&mut self, handle: i32, data: &[u8]) -> usize {
        let Some(OpenGameFile::Write { file, sync }) = self.open_files.get_mut(&handle) else {
            return 0;
        };
        if let Err(err) = file.write_all(data) {
            tracing::warn!(handle, %err, "qagame G_FS_WRITE failed");
            return 0;
        }
        if *sync {
            let _ = file.flush();
        }
        data.len()
    }

    fn fs_rename(&mut self, from: &str, to: &str) -> bool {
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

    fn fs_seek(&mut self, handle: i32, offset: i64, origin: i32) -> i32 {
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
        }
    }

    fn fs_tell(&mut self, handle: i32) -> i32 {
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
        }
    }

    fn fs_close(&mut self, handle: i32) {
        if let Some(OpenGameFile::Write { mut file, .. }) = self.open_files.remove(&handle) {
            let _ = file.flush();
        }
    }

    fn set_brush_model(&mut self, _entity_num: i32, model_name: &str) -> Option<(i32, Vec3, Vec3)> {
        let idx = model_name.strip_prefix('*')?.parse::<usize>().ok()?;
        let (mins, maxs) = self.world.collision().inline_model_bounds(idx)?;
        Some((idx as i32, mins, maxs))
    }

    fn link_entity(&mut self, entity: LinkedEntity) {
        self.world.collision_mut().link_entity(entity);
    }

    fn unlink_entity(&mut self, entity_num: i32) {
        self.world.collision_mut().unlink_entity(entity_num);
    }

    fn register_tag(&mut self, filename: &str) -> i32 {
        let trimmed = filename.trim();
        if trimmed.is_empty() {
            return 0;
        }
        if let Some(pos) = self
            .tag_files
            .iter()
            .position(|tf| tf.filename.eq_ignore_ascii_case(trimmed))
        {
            return (pos + 1) as i32;
        }
        if self.tag_files.len() >= MAX_TAG_FILES {
            tracing::warn!(filename = trimmed, "MAX_TAG_FILES reached");
            return 0;
        }
        let Ok(bytes) = self.vfs.read_bytes(trimmed) else {
            tracing::debug!(
                filename = trimmed,
                "G_REGISTERTAG: .tag file not found in VFS"
            );
            return 0;
        };
        let Some(tags) = parse_tag_file(&bytes) else {
            tracing::warn!(filename = trimmed, "G_REGISTERTAG: invalid TAG3 file");
            return 0;
        };
        self.tag_files.push(LoadedTagFile {
            filename: trimmed.to_owned(),
            tags,
        });
        self.tag_files.len() as i32
    }

    fn get_tag(
        &self,
        _client_num: i32,
        tag_file_num: i32,
        tag_name: &str,
    ) -> Option<([f32; 3], [[f32; 3]; 3])> {
        let idx = usize::try_from(tag_file_num.checked_sub(1)?).ok()?;
        let tf = self.tag_files.get(idx)?;
        tf.tags
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(tag_name))
            .map(|t| (t.origin, t.axis))
    }

    fn register_sound(&mut self, sample: &str, _compressed: bool) -> i32 {
        let trimmed = sample.trim();
        if trimmed.is_empty() {
            return 0;
        }
        if let Some(pos) = self
            .sounds
            .iter()
            .position(|s| s.name.eq_ignore_ascii_case(trimmed))
        {
            return (pos + 1) as i32;
        }
        if self.sounds.len() >= MAX_REGISTERED_SOUNDS {
            tracing::warn!(sample = trimmed, "MAX_REGISTERED_SOUNDS reached");
            return 0;
        }

        let read_sound = |path: &str| -> Option<Vec<u8>> {
            self.resolve_home_file_path(path)
                .filter(|p| p.is_file())
                .and_then(|p| fs::read(p).ok())
                .or_else(|| self.vfs.read_bytes(path).ok())
                .or_else(|| self.vfs.read_discoverable_bytes(path).ok())
        };
        let bytes = read_sound(trimmed).or_else(|| {
            if trimmed.to_ascii_lowercase().ends_with(".wav") {
                None
            } else {
                read_sound(&format!("{trimmed}.wav"))
            }
        });
        let length_ms = bytes
            .as_deref()
            .and_then(parse_wav_duration_ms)
            .unwrap_or(0);
        self.sounds.push(RegisteredSound {
            name: trimmed.to_owned(),
            length_ms,
        });
        self.sounds.len() as i32
    }

    fn get_sound_length(&self, sfx_handle: i32) -> i32 {
        let Some(idx) = sfx_handle
            .checked_sub(1)
            .and_then(|v| usize::try_from(v).ok())
        else {
            return 0;
        };
        self.sounds.get(idx).map_or(0, |s| s.length_ms)
    }

    fn collision_world(&self) -> &dyn CollisionWorld {
        self.world.collision()
    }

    fn fatal_error(&self) -> Option<&str> {
        self.fatal_game_error.as_deref()
    }
}

/// Complete Protocol 84 / ETGold dedicated server (`etgold-ded` engine).
pub struct DedicatedServer {
    transport: UdpTransport,
    state: ServerState,
    challenges: ChallengeTable,
    master: MasterManager,
    rcon_guard: RconGuard,
    oob_limiter: OobQueryLimiter,
    suspicion: SuspicionTracker,
    demo_buffer: RollingDemoBuffer,
    admin_review: AdminReviewState,
    fingerprints: FingerprintStore,
    hosts: GameHostPair,
    game_initialized: bool,
    restart_time_ms: Option<i32>,
    last_restart_frame: Option<u64>,
    rx_buf: Vec<u8>,
    frame_count: u64,
    shutting_down: bool,
}

impl DedicatedServer {
    /// Bind the UDP socket, mount the VFS, validate startup configuration (including #50
    /// `sv_etgoldRequiredMessage` and mixed Classic/Native rotation warnings), and initialize a
    /// [`DedicatedServer`] with explicit Classic and Native [`GameHost`] implementations.
    ///
    /// At every map load, the server automatically activates `classic_game` for Classic IBSP maps
    /// and `native_game` for Native ETGold World / vehicle / >64-player maps.
    pub fn bind_with_hosts(
        mut config: ServerConfig,
        classic_game: Box<dyn GameHost>,
        native_game: Box<dyn GameHost>,
    ) -> Result<Self, ServerError> {
        let bind_addr = config.resolved_bind_addr().map_err(ServerError::Config)?;
        config.bind_addr = bind_addr;
        let transport = UdpTransport::bind(bind_addr, UdpTransportConfig::default())?;
        let vfs_cfg = VfsConfig {
            base_path: config.fs_basepath.clone(),
            home_path: config.fs_homepath.clone(),
            fs_game: config.fs_game.clone(),
            fs_basegame: config.fs_basegame.clone(),
        };
        let mut vfs = Vfs::mount(vfs_cfg)?;

        // Rotation entries that ship as ETGold World maps are Native whatever the operator wrote.
        for map in &mut config.map_rotation {
            if vfs.exists_discoverable(&format!("maps/{}.egw", map.name)) {
                map.is_egw_world = true;
            }
        }

        let mut startup_warnings = Vec::new();
        let (mut effective_etgold_message, msg_warn) = config.resolved_etgold_required_message();
        if let Some(warning) = msg_warn {
            tracing::warn!("{warning}");
            startup_warnings.push(warning);
        }
        if let Some(rot_warn) = check_mixed_map_rotation(&config.map_rotation) {
            tracing::warn!("{rot_warn}");
            startup_warnings.push(rot_warn);
        }

        let mut cvars = CvarRegistry::new();
        register_server_cvars(&mut cvars, &config, &effective_etgold_message);

        // Apply all CLI `+set*` cvars into `CvarRegistry` before `GAME_INIT` and sync `ServerConfig`
        // so arbitrary mod cvars and engine settings take effect immediately (#67).
        let initial_cvars = config.initial_cvars.clone();
        for (name, value, raw_flags) in &initial_cvars {
            let extra_flags = CvarFlags::from_bits_truncate(*raw_flags);
            let _ = cvars.force_set(name, value);
            if !extra_flags.is_empty() {
                cvars.add_flags(name, extra_flags);
            }
            let _ = sync_server_config_cvar(&mut config, name, value);
            if name.eq_ignore_ascii_case("sv_cheats") {
                cvars.set_cheats_enabled(value.trim() != "0");
            } else if name.eq_ignore_ascii_case("sv_etgoldRequiredMessage") {
                let (msg, warn) = validate_etgold_required_message(Some(value));
                if let Some(w) = warn {
                    tracing::warn!("{w}");
                    startup_warnings.push(w);
                }
                effective_etgold_message = msg;
            }
        }
        let _ = cvars.force_set(
            "g_needpass",
            if config.g_password.is_empty() {
                "0"
            } else {
                "1"
            },
        );

        let master = MasterManager::from_slots(&config.effective_master_slots(), config.dedicated);
        let checksum_feed = 0x5EED_4784_i32;
        let pure_manifest = PureManifest::from_vfs(&mut vfs, checksum_feed, None);
        let max_slots = config.max_clients.clamp(1, NATIVE_MAX_CLIENTS);
        let clients = (0..max_slots).map(|_| None).collect();

        let initial_mode = config
            .map_rotation
            .first()
            .map_or(EtGoldServerMode::Classic, MapDescriptor::required_mode);

        let mut state = ServerState {
            config,
            cvars,
            vfs,
            world: ServerWorld::default(),
            clients,
            pure_manifest,
            mode: initial_mode,
            effective_etgold_message,
            startup_warnings,
            server_id: 1,
            snap_flag_server_bit: 0,
            checksum_feed,
            level_time_ms: 0,
            started_at: Instant::now(),
            cmd_args: CmdArgs::tokenize(""),
            pending_console_cmds: VecDeque::new(),
            pending_drops: Vec::new(),
            open_files: HashMap::new(),
            next_file_handle: 1,
            tag_files: Vec::new(),
            sounds: Vec::new(),
            vm_cvar_handles: Vec::new(),
            vm_cvar_index: HashMap::new(),
            rcon_redirect: None,
            master_dirty: false,
            fatal_game_error: None,
        };
        state.sync_info_configstrings();

        Ok(Self {
            transport,
            state,
            challenges: ChallengeTable::new(),
            master,
            rcon_guard: RconGuard::new(),
            oob_limiter: OobQueryLimiter::default(),
            suspicion: SuspicionTracker::default(),
            demo_buffer: RollingDemoBuffer::default(),
            admin_review: AdminReviewState::new(),
            fingerprints: FingerprintStore::default(),
            hosts: GameHostPair {
                classic: classic_game,
                native: native_game,
                active: initial_mode,
            },
            game_initialized: false,
            restart_time_ms: None,
            last_restart_frame: None,
            rx_buf: vec![0u8; MAX_PACKETLEN * 2],
            frame_count: 0,
            shutting_down: false,
        })
    }

    /// Bind a [`DedicatedServer`] with a custom Classic [`GameHost`] and the built-in
    /// [`NativeVehicleGameHost`] for Native maps.
    pub fn bind_with_game(
        config: ServerConfig,
        classic_game: Box<dyn GameHost>,
    ) -> Result<Self, ServerError> {
        Self::bind_with_hosts(config, classic_game, Box::new(NativeVehicleGameHost::new()))
    }

    /// Bind a [`DedicatedServer`] that supports both Classic maps (auto-discovering `qagame.mp.*`
    /// if installed, otherwise falling back to [`BuiltinClassicGameHost`]) and Native `.egw` maps
    /// ([`NativeVehicleGameHost`]), selecting the active host automatically per map.
    pub fn bind(mut config: ServerConfig) -> Result<Self, ServerError> {
        let classic_game: Box<dyn GameHost> = if let Some((path, inferred_fs_game)) =
            discover_qagame_library(&config, false)
        {
            if let Some(mod_dir) = inferred_fs_game {
                config.fs_game = mod_dir;
            }
            match NativeGameHost::load(&path) {
                Ok(host) => Box::new(host),
                Err(err) => {
                    tracing::warn!(
                        path = %path.display(),
                        %err,
                        "could not load discovered qagame module; falling back to built-in Classic host"
                    );
                    Box::new(BuiltinClassicGameHost::new(Vec3::ZERO))
                }
            }
        } else {
            Box::new(BuiltinClassicGameHost::new(Vec3::ZERO))
        };
        Self::bind_with_hosts(config, classic_game, Box::new(NativeVehicleGameHost::new()))
    }

    /// Local bound UDP address.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.transport.local_addr()
    }

    /// Active server mode (`Classic` or `Native`).
    #[must_use]
    pub const fn mode(&self) -> EtGoldServerMode {
        self.state.mode
    }

    /// Effective ASCII rejection/disconnect message for legacy clients (#50).
    #[must_use]
    pub fn etgold_required_message(&self) -> &str {
        &self.state.effective_etgold_message
    }

    /// Startup warnings emitted during configuration validation (e.g. invalid
    /// `sv_etgoldRequiredMessage` override or mixed Classic/Native rotation).
    #[must_use]
    pub fn startup_warnings(&self) -> &[String] {
        &self.state.startup_warnings
    }

    /// Currently loaded map stem.
    #[must_use]
    pub fn map_name(&self) -> &str {
        &self.state.world.map_name
    }

    /// Number of connected/primed/active clients.
    #[must_use]
    pub fn active_client_count(&self) -> usize {
        self.state.active_client_count()
    }

    /// Active server cvar registry.
    #[must_use]
    pub const fn cvars(&self) -> &CvarRegistry {
        &self.state.cvars
    }

    /// Mutable access to the master manager (e.g. to inject test master addresses).
    pub fn master_mut(&mut self) -> &mut MasterManager {
        &mut self.master
    }

    /// Active `sv_pure` manifest.
    #[must_use]
    pub const fn pure_manifest(&self) -> &PureManifest {
        &self.state.pure_manifest
    }

    /// Server-side cheat detection tracker (flag-for-review only, never auto-bans; #55).
    #[must_use]
    pub const fn suspicion(&self) -> &SuspicionTracker {
        &self.suspicion
    }

    /// Mutable access to [`SuspicionTracker`].
    pub fn suspicion_mut(&mut self) -> &mut SuspicionTracker {
        &mut self.suspicion
    }

    /// Rolling server demo ring buffer for report/flag evidence clips (#55).
    #[must_use]
    pub const fn demo_buffer(&self) -> &RollingDemoBuffer {
        &self.demo_buffer
    }

    /// Mutable access to [`RollingDemoBuffer`].
    pub fn demo_buffer_mut(&mut self) -> &mut RollingDemoBuffer {
        &mut self.demo_buffer
    }

    /// Admin review console state (first-person spectate, flagged queue, clips; #55).
    #[must_use]
    pub const fn admin_review(&self) -> &AdminReviewState {
        &self.admin_review
    }

    /// Mutable access to [`AdminReviewState`].
    pub fn admin_review_mut(&mut self) -> &mut AdminReviewState {
        &mut self.admin_review
    }

    /// Per-server passive player fingerprint store (#55).
    #[must_use]
    pub const fn fingerprints(&self) -> &FingerprintStore {
        &self.fingerprints
    }

    /// Mutable access to [`FingerprintStore`].
    pub fn fingerprints_mut(&mut self) -> &mut FingerprintStore {
        &mut self.fingerprints
    }

    /// Load a map from the VFS by [`MapDescriptor`] (resolving ETGold World `.egw` when
    /// `descriptor.is_egw_world` or `maps/<name>.egw` is present, otherwise IBSP v47 `.bsp`),
    /// decide Classic vs Native mode (#50), disconnect legacy clients on Classic -> Native
    /// transitions (#50), and initialize the game module.
    /// Describe `name` for a map change (`map` command or startup `+map`).
    ///
    /// As in ET, the latched `sv_maxclients` and `g_gametype` take effect on the map change, so
    /// `set sv_maxclients 128; map oasis` enters Native mode and a later `set sv_maxclients 32;
    /// map oasis` returns to Classic. An ETGold World (`maps/<name>.egw`) is always Native.
    pub fn map_descriptor(&mut self, name: &str) -> MapDescriptor {
        let cvars = &mut self.state.cvars;
        cvars.apply_latched_cvar("sv_maxclients");
        cvars.apply_latched_cvar("g_gametype");
        let max_clients = cvars
            .get("sv_maxclients")
            .map_or(self.state.config.max_clients, |c| {
                usize::try_from(c.as_i32()).unwrap_or(1)
            })
            .clamp(1, NATIVE_MAX_CLIENTS);
        let gametype = cvars
            .get("g_gametype")
            .map_or(self.state.config.gametype, |c| c.as_i32());
        let mut desc = MapDescriptor {
            name: name.to_owned(),
            is_egw_world: self
                .state
                .vfs
                .exists_discoverable(&format!("maps/{name}.egw")),
            max_clients,
            max_entities: CLASSIC_MAX_GENTITIES,
            gametype,
            uses_vehicles: false,
        };
        if desc.required_mode() == EtGoldServerMode::Native {
            desc.max_entities = NATIVE_MAX_GENTITIES;
        }
        desc
    }

    pub fn load_map_from_vfs(&mut self, descriptor: &MapDescriptor) -> Result<(), ServerError> {
        let egw_path = format!("maps/{}.egw", descriptor.name);
        if descriptor.is_egw_world || self.state.vfs.exists_discoverable(&egw_path) {
            self.state.vfs.clear_referenced_paks();
            let manifest_bytes = self
                .state
                .vfs
                .read_bytes(&egw_path)
                .or_else(|_| self.state.vfs.read_discoverable_bytes(&egw_path))
                .map_err(|_| ServerError::MapNotFound(descriptor.name.clone()))?;
            let manifest_text = etgold_vfs::decode_et_text(&manifest_bytes);
            let manifest = EgwManifest::parse(&manifest_text)
                .map_err(|err| ServerError::Config(err.to_string()))?;
            let mut tile_data = Vec::with_capacity(manifest.tiles.len());
            for tile in &manifest.tiles {
                let bytes = self
                    .state
                    .vfs
                    .read_bytes(&tile.height_path)
                    .or_else(|_| self.state.vfs.read_discoverable_bytes(&tile.height_path))?;
                let decoded = EgwHeightfieldTileData::decode_ehf(&bytes)
                    .map_err(|err| ServerError::Config(err.to_string()))?;
                tile_data.push(EgwHeightfieldData::new(tile.clone(), decoded));
            }
            let world = EgwCollisionWorld::from_manifest(&manifest, tile_data);
            let mut egw_desc = descriptor.clone();
            egw_desc.is_egw_world = true;
            egw_desc.max_entities = egw_desc.max_entities.max(NATIVE_MAX_GENTITIES);
            return self.load_map_with_world(&egw_desc, Box::new(world));
        }

        self.state.vfs.clear_referenced_paks();
        let map_path = format!("maps/{}.bsp", descriptor.name);
        let raw_bytes = self
            .state
            .vfs
            .read_bytes(&map_path)
            .or_else(|_| self.state.vfs.read_discoverable_bytes(&map_path))
            .map_err(|_| ServerError::MapNotFound(descriptor.name.clone()))?;
        let bsp = BspMap::parse(&raw_bytes)?;
        let raw_entities = extract_raw_entity_lump(&raw_bytes, &bsp);
        let world = IbspCollisionWorld::from_bsp(&bsp, raw_entities);
        self.load_map_with_world(descriptor, Box::new(world))
    }

    /// Load a map using an explicit [`CollisionWorld`] (useful for unit/integration tests and
    /// future ETGold World `.egw` loaders), enforcing all #50 mode-gating transitions and
    /// automatically selecting the Classic or Native [`GameHost`] for the map.
    pub fn load_map_with_world(
        &mut self,
        descriptor: &MapDescriptor,
        collision: Box<dyn CollisionWorld>,
    ) -> Result<(), ServerError> {
        let now = Instant::now();
        let prev_mode = self.state.mode;
        let next_mode = descriptor.required_mode();

        // Shut down previous map cleanly in the currently active game host.
        if self.game_initialized {
            self.hosts.active_mut().shutdown(false, &mut self.state);
            self.game_initialized = false;
        }
        // Flush and close any file handles left open by the previous game host.
        let open_handles: Vec<i32> = self.state.open_files.keys().copied().collect();
        for handle in open_handles {
            self.state.fs_close(handle);
        }

        // Classic -> Native transition (#50, plan §3.4): disconnect every connected legacy client
        // with a reliable `disconnect "<message>"` command BEFORE switching map state.
        if prev_mode == EtGoldServerMode::Classic && next_mode == EtGoldServerMode::Native {
            let reason = self.state.effective_etgold_message.clone();
            for slot in self.state.clients.iter_mut() {
                if let Some(client) = slot.as_mut()
                    && client.is_legacy_client()
                    && matches!(
                        client.state,
                        ClientSlotState::Connected
                            | ClientSlotState::Primed
                            | ClientSlotState::Active
                    )
                {
                    let addr = client.addr;
                    let dgrams = client.drop_with_reason(&reason, now);
                    for dgram in dgrams {
                        let _ = self.transport.send_to(&dgram, addr);
                    }
                    tracing::info!(
                        client_num = client.client_num,
                        %addr,
                        map = %descriptor.name,
                        "dropped legacy client on Classic -> Native map change"
                    );
                }
            }
        }

        self.restart_time_ms = None;
        self.last_restart_frame = None;
        self.state.mode = next_mode;
        self.hosts.active = next_mode;
        self.state.server_id = self.state.server_id.wrapping_add(1).max(1);
        self.state.snap_flag_server_bit ^= SNAPFLAG_SERVERCOUNT;
        self.state.checksum_feed = self
            .state
            .checksum_feed
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223)
            ^ self.state.server_id;
        self.state.level_time_ms = 100;
        self.state.fatal_game_error = None;
        self.state.tag_files.clear();
        self.state.sounds.clear();
        self.state.world.replace_map(&descriptor.name, collision);

        // Resize client table for the new map's max_clients. When transitioning from a larger
        // Native slot table to a smaller Classic table, disconnect and truncate slots >= target
        // BEFORE initializing the next host so `qagame` never receives an OOB client slot (#62).
        let target_slots = descriptor.max_clients.clamp(
            1,
            match next_mode {
                EtGoldServerMode::Classic => CLASSIC_MAX_CLIENTS,
                EtGoldServerMode::Native => NATIVE_MAX_CLIENTS,
            },
        );
        self.state.config.max_clients = target_slots;
        self.state.config.max_entities = descriptor.max_entities;
        self.state.config.gametype = descriptor.gametype;
        if self.state.clients.len() > target_slots {
            for slot in &mut self.state.clients[target_slots..] {
                if let Some(client) = slot.as_mut()
                    && matches!(
                        client.state,
                        ClientSlotState::Connected
                            | ClientSlotState::Primed
                            | ClientSlotState::Active
                    )
                {
                    let addr = client.addr;
                    for dgram in client
                        .drop_with_reason("Server switched to a map with fewer player slots", now)
                    {
                        let _ = self.transport.send_to(&dgram, addr);
                    }
                }
                *slot = None;
            }
            self.state.clients.truncate(target_slots);
        } else if self.state.clients.len() < target_slots {
            self.state.clients.resize_with(target_slots, || None);
        }

        // Refresh `sv_pure` manifest with the new `checksum_feed` and map scope.
        self.state.pure_manifest = PureManifest::from_vfs(
            &mut self.state.vfs,
            self.state.checksum_feed,
            Some(&descriptor.name),
        );
        self.state.sync_info_configstrings();
        let _ = self.state.cvars.force_set("mapname", &descriptor.name);
        let _ = self
            .state
            .cvars
            .force_set("sv_serverid", &self.state.server_id.to_string());

        // Reset remaining connected (ETGold or Classic) clients for the new map gamestate.
        let mut surviving_slots = Vec::new();
        for (slot_idx, slot) in self.state.clients.iter_mut().enumerate() {
            if let Some(client) = slot.as_mut()
                && matches!(
                    client.state,
                    ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active
                )
            {
                client.reset_for_map_change();
                client.pure_verified = !self.state.config.sv_pure;
                surviving_slots.push(slot_idx);
            }
        }

        self.hosts.active_mut().init(
            self.state.level_time_ms,
            self.state.checksum_feed,
            false,
            &mut self.state,
        )?;
        self.game_initialized = true;
        // Standard idTech3 / ET:Legacy `SV_SpawnServer` settle frames (+100 ms x 3) so deferred
        // map entity spawns (`FinishSpawningItem`, `G_FindTeams`, `func_constructible`) complete
        // before publishing referenced paks and re-attaching surviving clients (#60).
        for _ in 0..3 {
            self.state.level_time_ms = self.state.level_time_ms.saturating_add(100);
            self.hosts
                .active_mut()
                .run_frame(self.state.level_time_ms, &mut self.state)?;
        }
        // Populate static entity baselines (`SV_CreateBaseline`) after map-load settle frames (#64).
        let baseline_entities = self.hosts.active().snapshot_entities();
        self.state.world.populate_baselines(&baseline_entities);
        self.state
            .pure_manifest
            .refresh_referenced_from_vfs(&self.state.vfs);
        self.state.sync_info_configstrings();

        // Re-register surviving clients with the newly initialized game host (matching
        // `SV_SpawnServer` `GAME_CLIENT_CONNECT(..., firstTime = false)`) and proactively send
        // the new map's gamestate (#66).
        for slot_idx in surviving_slots {
            match self.hosts.active_mut().client_connect(
                slot_idx as i32,
                false,
                false,
                &mut self.state,
            ) {
                Ok(None) => {
                    self.send_gamestate_to_client(slot_idx, now);
                }
                Ok(Some(reason)) => {
                    if let Some(client) = self.state.clients[slot_idx].as_mut() {
                        let addr = client.addr;
                        for dgram in client.drop_with_reason(&reason, now) {
                            let _ = self.transport.send_to(&dgram, addr);
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        client_num = slot_idx,
                        %err,
                        "GAME_CLIENT_CONNECT failed for surviving client after map change"
                    );
                    if let Some(client) = self.state.clients[slot_idx].as_mut() {
                        let addr = client.addr;
                        let reason = format!("Reconnect failed on map change: {err}");
                        for dgram in client.drop_with_reason(&reason, now) {
                            let _ = self.transport.send_to(&dgram, addr);
                        }
                    }
                }
            }
        }

        self.master.request_immediate_heartbeat();

        tracing::info!(
            map = %descriptor.name,
            mode = %self.state.mode,
            server_id = self.state.server_id,
            max_clients = self.state.effective_max_clients(),
            "loaded map"
        );
        Ok(())
    }

    /// Drain incoming UDP datagrams (bounded by [`MAX_DATAGRAMS_PER_FRAME`]), process OOB and
    /// sequenced client messages, step the game frame, emit snapshots/downloads, and send due
    /// master heartbeats.
    pub fn tick(&mut self, dt_ms: i32, now: Instant) -> Result<(), ServerError> {
        if self.shutting_down {
            return Ok(());
        }

        self.poll_network(now);
        self.process_pending_drops(now);
        self.process_pending_console_commands(now);

        self.state.level_time_ms = self.state.level_time_ms.saturating_add(dt_ms.max(0));
        if let Some(restart_at) = self.restart_time_ms
            && self.state.level_time_ms >= restart_at
        {
            self.restart_time_ms = None;
            self.perform_map_restart(now)?;
        }
        self.hosts
            .active_mut()
            .run_frame(self.state.level_time_ms, &mut self.state)?;
        self.process_pending_drops(now);

        self.expire_zombies_and_timeouts(now);
        self.record_demo_frame();
        self.send_client_messages(now);

        self.sync_master_if_dirty();
        for (target, pkt) in self.master.poll_due(now) {
            let _ = self.transport.send_to(&pkt, target);
        }

        self.frame_count = self.frame_count.wrapping_add(1);
        Ok(())
    }

    /// Execute a console / RCON command string on the server (splitting `;`-chained commands and
    /// enforcing a `vstr` recursion cap), returning human-readable output (#67).
    pub fn execute_console_command(&mut self, line: &str, now: Instant) -> String {
        self.execute_console_command_inner(line, now, 0)
    }

    fn execute_console_command_inner(
        &mut self,
        line: &str,
        now: Instant,
        vstr_depth: usize,
    ) -> String {
        let pieces = split_console_commands(line);
        if pieces.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        for piece in pieces {
            let part = self.execute_single_console_command(&piece, now, vstr_depth);
            out.push_str(&part);
        }
        self.sync_master_if_dirty();
        out
    }

    fn sync_master_if_dirty(&mut self) {
        if !self.state.master_dirty {
            return;
        }
        self.state.master_dirty = false;
        self.master.set_dedicated(self.state.config.dedicated);
        let slots = self.state.config.effective_master_slots();
        for (idx, slot) in slots.iter().enumerate() {
            let _ = self.master.set_slot(idx + 1, slot.as_deref());
        }
    }

    /// Idempotently disconnect and zombie a single client slot, notifying `qagame` once when
    /// initialized, transmitting reliable `disconnect "<reason>"` datagrams, and clearing any
    /// active download (#66).
    fn drop_client_slot(&mut self, slot_idx: usize, reason: &str, now: Instant) -> bool {
        let is_live = self
            .state
            .clients
            .get(slot_idx)
            .and_then(Option::as_ref)
            .is_some_and(|c| !matches!(c.state, ClientSlotState::Free | ClientSlotState::Zombie));
        if !is_live {
            return false;
        }
        if self.game_initialized {
            let _ = self
                .hosts
                .active_mut()
                .client_disconnect(slot_idx as i32, &mut self.state);
        }
        if let Some(Some(client)) = self.state.clients.get_mut(slot_idx) {
            let addr = client.addr;
            let dgrams = client.drop_with_reason(reason, now);
            for d in dgrams {
                let _ = self.transport.send_to(&d, addr);
            }
            client.download = None;
        }
        true
    }

    fn is_client_slot_live_and_undropped(&self, slot_idx: usize) -> bool {
        let live = self
            .state
            .clients
            .get(slot_idx)
            .and_then(Option::as_ref)
            .is_some_and(|c| !matches!(c.state, ClientSlotState::Free | ClientSlotState::Zombie));
        live && !self
            .state
            .pending_drops
            .iter()
            .any(|(idx, _)| *idx == slot_idx)
    }

    fn set_console_cvar(
        &mut self,
        name: &str,
        value: &str,
        extra_flags: CvarFlags,
        latched: bool,
    ) -> String {
        let prev_val = self.state.cvars.get_str(name).map(str::to_owned);
        let prev_flags = self.state.cvars.get(name).map(Cvar::flags);
        let res = if latched {
            self.state.cvars.set_latched(name, value)
        } else {
            self.state.cvars.set_with_flags(name, value, extra_flags)
        };
        match res {
            Ok(cv) => {
                let canonical = cv.name().to_owned();
                let active_val = cv.value().to_owned();
                let pending_latch = cv.latched_value().map(str::to_owned);
                let flags = cv.flags();
                let active_changed = prev_val.as_deref() != Some(active_val.as_str());
                let flags_changed = prev_flags != Some(flags);
                if active_changed {
                    self.state.sync_config_from_cvar(&canonical, &active_val);
                }
                if (active_changed || flags_changed)
                    && flags.intersects(CvarFlags::SERVERINFO | CvarFlags::SYSTEMINFO)
                {
                    self.state.sync_and_broadcast_info_configstrings(flags);
                }
                if pending_latch.is_some() {
                    format!("\"{canonical}\" will be changed upon restarting.\n")
                } else {
                    format!("\"{canonical}\" set to \"{active_val}\"\n")
                }
            }
            Err(err) => format!("{err}\n"),
        }
    }

    fn execute_single_console_command(
        &mut self,
        trimmed: &str,
        now: Instant,
        vstr_depth: usize,
    ) -> String {
        if trimmed.is_empty() {
            return String::new();
        }
        let args = CmdArgs::tokenize(trimmed);
        let cmd = args.argv(0).to_owned();
        if cmd.eq_ignore_ascii_case("status") {
            let mut out = format!(
                "map: {} (mode: {})\nnum score ping name address\n",
                self.state.world.map_name, self.state.mode
            );
            for client in self.state.clients.iter().flatten() {
                if matches!(
                    client.state,
                    ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active
                ) {
                    out.push_str(&format!(
                        "{:<3} {:<5} {:<4} {} {}\n",
                        client.client_num,
                        client.score,
                        client.ping_ms,
                        client.name(),
                        client.addr
                    ));
                }
            }
            return out;
        }
        if cmd.eq_ignore_ascii_case("say") && args.argc() > 1 {
            let msg = args.args_from(1).replace('"', "'");
            self.state
                .send_server_command(-1, &format!("chat \"console: {msg}\""));
            return format!("console: {msg}\n");
        }
        if cmd.eq_ignore_ascii_case("kick") && args.argc() >= 2 {
            let target = args.argv(1);
            let matches: Vec<(usize, String)> = self
                .state
                .clients
                .iter()
                .enumerate()
                .filter_map(|(idx, slot)| {
                    let c = slot.as_ref()?;
                    if !matches!(
                        c.state,
                        ClientSlotState::Connected
                            | ClientSlotState::Primed
                            | ClientSlotState::Active
                    ) {
                        return None;
                    }
                    if c.name().eq_ignore_ascii_case(target) || c.client_num.to_string() == target {
                        Some((idx, c.name().to_owned()))
                    } else {
                        None
                    }
                })
                .collect();
            let mut kicked = Vec::new();
            for (slot_idx, name) in matches {
                if self.drop_client_slot(slot_idx, "was kicked", now) {
                    kicked.push(name);
                }
            }
            if kicked.is_empty() {
                return format!("Player '{target}' is not on the server.\n");
            }
            return format!("Kicked: {}\n", kicked.join(", "));
        }
        if cmd.eq_ignore_ascii_case("clientkick") && args.argc() >= 2 {
            let raw_slot = args.argv(1);
            let reason = if args.argc() >= 3 {
                args.args_from(2)
            } else {
                "was kicked".to_owned()
            };
            if let Ok(slot_idx) = raw_slot.parse::<usize>()
                && self.drop_client_slot(slot_idx, &reason, now)
            {
                return format!("Kicked client {slot_idx}\n");
            }
            return format!("Client slot '{raw_slot}' is not active.\n");
        }
        if cmd.eq_ignore_ascii_case("kickall") {
            let reason = if args.argc() >= 2 {
                args.args_from(1)
            } else {
                "was kicked".to_owned()
            };
            let slots: Vec<usize> = self
                .state
                .clients
                .iter()
                .enumerate()
                .filter_map(|(idx, slot)| {
                    let c = slot.as_ref()?;
                    matches!(
                        c.state,
                        ClientSlotState::Connected
                            | ClientSlotState::Primed
                            | ClientSlotState::Active
                    )
                    .then_some(idx)
                })
                .collect();
            let mut count = 0usize;
            for slot_idx in slots {
                if self.drop_client_slot(slot_idx, &reason, now) {
                    count += 1;
                }
            }
            return format!("Kicked {count} client(s).\n");
        }
        if cmd.eq_ignore_ascii_case("cvarlist") {
            let prefix = if args.argc() >= 2 {
                args.argv(1).to_ascii_lowercase()
            } else {
                String::new()
            };
            let mut out = String::new();
            let mut count = 0usize;
            for cvar in self.state.cvars.iter() {
                if !prefix.is_empty() && !cvar.name().to_ascii_lowercase().starts_with(&prefix) {
                    continue;
                }
                let f = cvar.flags();
                let s = if f.contains(CvarFlags::SERVERINFO) {
                    'S'
                } else {
                    ' '
                };
                let u = if f.contains(CvarFlags::USERINFO) {
                    'U'
                } else {
                    ' '
                };
                let r = if f.contains(CvarFlags::ROM) { 'R' } else { ' ' };
                let i = if f.contains(CvarFlags::INIT) {
                    'I'
                } else {
                    ' '
                };
                let a = if f.contains(CvarFlags::ARCHIVE) {
                    'A'
                } else {
                    ' '
                };
                let l = if f.contains(CvarFlags::LATCH) {
                    'L'
                } else {
                    ' '
                };
                let c = if f.contains(CvarFlags::CHEAT) {
                    'C'
                } else {
                    ' '
                };
                out.push_str(&format!(
                    "{s}{u}{r}{i}{a}{l}{c} {} \"{}\"\n",
                    cvar.name(),
                    cvar.value()
                ));
                count += 1;
            }
            out.push_str(&format!("{count} total cvars\n"));
            return out;
        }
        if cmd.eq_ignore_ascii_case("reset") && args.argc() >= 2 {
            let name = args.argv(1).to_owned();
            let prev_val = self.state.cvars.get_str(&name).map(str::to_owned);
            return match self.state.cvars.reset(&name) {
                Ok(cv) => {
                    let canonical = cv.name().to_owned();
                    let active_val = cv.value().to_owned();
                    let pending_latch = cv.latched_value().map(str::to_owned);
                    let flags = cv.flags();
                    if prev_val.as_deref() != Some(active_val.as_str()) {
                        self.state.sync_config_from_cvar(&canonical, &active_val);
                        if flags.intersects(CvarFlags::SERVERINFO | CvarFlags::SYSTEMINFO) {
                            self.state.sync_and_broadcast_info_configstrings(flags);
                        }
                    }
                    if pending_latch.is_some() {
                        format!("\"{canonical}\" will be reset upon restarting.\n")
                    } else {
                        format!("\"{canonical}\" reset to \"{active_val}\"\n")
                    }
                }
                Err(err) => format!("{err}\n"),
            };
        }
        if cmd.eq_ignore_ascii_case("serverinfo") {
            let info = self.state.build_serverinfo();
            let mut out = String::from("Server info settings:\n");
            for (k, v) in info.iter() {
                out.push_str(&format!("{k:<24} {v}\n"));
            }
            return out;
        }
        if cmd.eq_ignore_ascii_case("systeminfo") {
            let info = self.state.build_systeminfo();
            let mut out = String::from("System info settings:\n");
            for (k, v) in info.iter() {
                out.push_str(&format!("{k:<24} {v}\n"));
            }
            return out;
        }
        if cmd.eq_ignore_ascii_case("dumpuser") && args.argc() >= 2 {
            let target = args.argv(1);
            let found = self.state.clients.iter().flatten().find(|c| {
                matches!(
                    c.state,
                    ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active
                ) && (c.client_num.to_string() == target || c.name().eq_ignore_ascii_case(target))
            });
            let Some(client) = found else {
                return format!("Player '{target}' is not on the server.\n");
            };
            let mut out = String::from("userinfo\n--------\n");
            for (k, v) in client.userinfo.iter() {
                out.push_str(&format!("{k:<20} {v}\n"));
            }
            return out;
        }
        if (cmd.eq_ignore_ascii_case("map") || cmd.eq_ignore_ascii_case("devmap"))
            && args.argc() >= 2
        {
            let cheats = cmd.eq_ignore_ascii_case("devmap");
            self.state.cvars.set_cheats_enabled(cheats);
            let _ = self
                .state
                .cvars
                .force_set("sv_cheats", if cheats { "1" } else { "0" });
            let map_name = args.argv(1).to_owned();
            let desc = self.map_descriptor(&map_name);
            return match self.load_map_from_vfs(&desc) {
                Ok(()) => format!("Loaded map {map_name}\n"),
                Err(err) => format!("Failed to load map {map_name}: {err}\n"),
            };
        }
        if cmd.eq_ignore_ascii_case("map_restart") {
            // Match ET:Legacy `SV_MapRestart_f` (`com_frameTime == sv.serverId` guard): ignore a
            // second `map_restart` queued during the same server frame (e.g. `G_configSet`
            // re-emitting `map_restart 0 5` inside `GAME_INIT(..., restart = qtrue)`).
            if self.last_restart_frame == Some(self.frame_count) {
                return String::new();
            }
            let delay_secs = if args.argc() >= 2 {
                args.argv(1).parse::<i32>().unwrap_or(0)
            } else {
                0
            };
            if delay_secs > 0 {
                self.restart_time_ms = Some(
                    self.state
                        .level_time_ms
                        .saturating_add(delay_secs.saturating_mul(1000)),
                );
                self.state.send_server_command(
                    -1,
                    &format!("cp \"Restarting in {delay_secs} seconds...\n\""),
                );
                return format!("Scheduled map_restart in {delay_secs}s\n");
            }
            let cur_gs = self.state.cvars.get_i32("gamestate").unwrap_or(-1);
            let has_gs_arg = args.argc() > 2;
            let req_gs = if has_gs_arg {
                args.argv(2).parse::<i32>().unwrap_or(0)
            } else {
                0
            };
            let target_gs = if has_gs_arg {
                if req_gs == 0 && cur_gs == 3 {
                    Some(2)
                } else if req_gs == cur_gs && req_gs != 0 {
                    None
                } else {
                    let not_warmup = req_gs != 2;
                    if (cur_gs == 4 || cur_gs == 3) && not_warmup {
                        None
                    } else if cur_gs == 5 && req_gs != 4 && not_warmup {
                        None
                    } else if req_gs == 5 {
                        Some(2)
                    } else {
                        Some(req_gs)
                    }
                }
            } else if cur_gs == 3 {
                Some(2)
            } else if cur_gs == 4 || cur_gs == 5 {
                None
            } else {
                Some(0)
            };
            let Some(new_gs) = target_gs else {
                return String::new();
            };
            let _ = self.state.cvars.force_set("gamestate", &new_gs.to_string());
            self.restart_time_ms = None;
            return match self.perform_map_restart(now) {
                Ok(()) => "Map restarted.\n".to_owned(),
                Err(err) => format!("Failed to restart map: {err}\n"),
            };
        }
        if cmd.eq_ignore_ascii_case("quit") {
            self.shutdown(now);
            return "Server shutting down.\n".to_owned();
        }
        if (cmd.eq_ignore_ascii_case("set")
            || cmd.eq_ignore_ascii_case("seta")
            || cmd.eq_ignore_ascii_case("sets")
            || cmd.eq_ignore_ascii_case("setu")
            || cmd.eq_ignore_ascii_case("setl"))
            && args.argc() >= 3
        {
            let name = args.argv(1).to_owned();
            let value = args.args_from(2);
            let extra_flags = if cmd.eq_ignore_ascii_case("seta") {
                CvarFlags::ARCHIVE
            } else if cmd.eq_ignore_ascii_case("sets") {
                CvarFlags::SERVERINFO
            } else if cmd.eq_ignore_ascii_case("setu") {
                CvarFlags::USERINFO
            } else {
                CvarFlags::empty()
            };
            let latched = cmd.eq_ignore_ascii_case("setl");
            return self.set_console_cvar(&name, &value, extra_flags, latched);
        }
        if cmd.eq_ignore_ascii_case("vstr") && args.argc() >= 2 {
            if vstr_depth >= MAX_VSTR_DEPTH {
                tracing::warn!(depth = vstr_depth, "aborted recursive vstr expansion");
                return "vstr recursion limit exceeded\n".to_owned();
            }
            let name = args.argv(1);
            if let Some(val) = self.state.cvars.get_str(name).map(str::to_owned) {
                return self.execute_console_command_inner(&val, now, vstr_depth + 1);
            }
            return format!("Cvar \"{name}\" not found\n");
        }
        if cmd.eq_ignore_ascii_case("exec") && args.argc() >= 2 {
            let raw_name = args.argv(1);
            let cfg_name = if raw_name.to_ascii_lowercase().ends_with(".cfg") {
                raw_name.to_owned()
            } else {
                format!("{raw_name}.cfg")
            };
            let bytes = self
                .state
                .resolve_home_file_path(&cfg_name)
                .filter(|p| p.is_file())
                .and_then(|p| fs::read(p).ok())
                .or_else(|| self.state.vfs.read_discoverable_bytes(&cfg_name).ok());
            let Some(bytes) = bytes else {
                return format!("couldn't exec {cfg_name}\n");
            };
            let text = etgold_vfs::decode_et_text(&bytes);
            for line in text.lines() {
                let without_comment = strip_cfg_line_comment(line);
                if !without_comment.trim().is_empty() {
                    self.state.send_console_command(0, without_comment);
                }
            }
            return format!("execing {cfg_name}\n");
        }
        if cmd.eq_ignore_ascii_case("nextmap") {
            if let Some(next_cmd) = self
                .state
                .cvars
                .get_str("nextmap")
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
            {
                if vstr_depth >= MAX_VSTR_DEPTH {
                    return "vstr recursion limit exceeded\n".to_owned();
                }
                return self.execute_console_command_inner(&next_cmd, now, vstr_depth + 1);
            }
            if !self.state.config.map_rotation.is_empty() {
                let current = &self.state.world.map_name;
                let next_idx = self
                    .state
                    .config
                    .map_rotation
                    .iter()
                    .position(|m| m.name.eq_ignore_ascii_case(current))
                    .map_or(0, |i| (i + 1) % self.state.config.map_rotation.len());
                let next_name = self.state.config.map_rotation[next_idx].name.clone();
                let desc = self.map_descriptor(&next_name);
                return match self.load_map_from_vfs(&desc) {
                    Ok(()) => format!("Loaded map {next_name}\n"),
                    Err(err) => format!("Failed to load map {next_name}: {err}\n"),
                };
            }
            return "No nextmap configured.\n".to_owned();
        }

        // Delegate to game host console command handler.
        self.state.cmd_args = args;
        match self.hosts.active_mut().console_command(&mut self.state) {
            Ok(true) => String::new(),
            Ok(false) => {
                if let Some(cv) = self.state.cvars.get(&cmd) {
                    if self.state.cmd_args.argc() == 1 {
                        let canonical = cv.name().to_owned();
                        let val = cv.value().to_owned();
                        let def = cv.reset_value().to_owned();
                        if let Some(latched) = cv.latched_value() {
                            return format!(
                                "\"{canonical}\" is:\"{val}\" default:\"{def}\" latched:\"{latched}\"\n"
                            );
                        }
                        return format!("\"{canonical}\" is:\"{val}\" default:\"{def}\"\n");
                    }
                    let val = self.state.cmd_args.args_from(1);
                    return self.set_console_cvar(&cmd, &val, CvarFlags::empty(), false);
                }
                format!("Unknown command \"{cmd}\"\n")
            }
            Err(err) => format!("Game error: {err}\n"),
        }
    }

    /// Perform a clean server shutdown: notify clients, shut down the game module, and emit
    /// `heartbeat flatline\n` to every configured master server.
    pub fn shutdown(&mut self, now: Instant) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        for slot_idx in 0..self.state.clients.len() {
            let _ = self.drop_client_slot(slot_idx, "Server quit", now);
        }
        if self.game_initialized {
            self.hosts.active_mut().shutdown(false, &mut self.state);
            self.game_initialized = false;
        }
        let open_handles: Vec<i32> = self.state.open_files.keys().copied().collect();
        for handle in open_handles {
            self.state.fs_close(handle);
        }
        self.sync_master_if_dirty();
        for (target, pkt) in self.master.build_shutdown_packets() {
            let _ = self.transport.send_to(&pkt, target);
        }
        tracing::info!("ETGold dedicated server shut down cleanly");
    }

    /// Returns `true` if [`Self::shutdown`] has been invoked.
    #[must_use]
    pub const fn is_shutting_down(&self) -> bool {
        self.shutting_down
    }

    fn poll_network(&mut self, now: Instant) {
        for _ in 0..MAX_DATAGRAMS_PER_FRAME {
            let recv = match self.transport.try_recv_from(&mut self.rx_buf) {
                Ok(Some(pkt)) => pkt,
                Ok(None) => break,
                Err(err) => {
                    tracing::debug!(%err, "UDP receive error");
                    break;
                }
            };
            let (len, from) = recv;
            if len == 0 {
                continue;
            }
            let packet = self.rx_buf[..len].to_vec();
            if is_oob_packet(&packet) {
                self.handle_oob_packet(&packet, from, now);
            } else {
                self.handle_client_packet(&packet, from, now);
            }
        }
    }

    fn handle_oob_packet(&mut self, packet: &[u8], from: SocketAddr, now: Instant) {
        let req = match parse_server_oob_packet(packet) {
            Ok(req) => req,
            Err(err) => {
                tracing::debug!(%from, %err, "ignored malformed OOB packet");
                return;
            }
        };

        match req {
            ServerOobRequest::GetInfo { challenge } => {
                if !self.oob_limiter.allow(from.ip(), now) {
                    return;
                }
                let info = self.state.build_info_response_info(challenge.as_deref());
                let reply = build_info_response(&info);
                let _ = self.transport.send_to(&reply, from);
            }
            ServerOobRequest::GetStatus { challenge } => {
                if !self.oob_limiter.allow(from.ip(), now) {
                    return;
                }
                let mut info = self.state.build_serverinfo();
                if let Some(ch) = challenge {
                    let _ = info.set("challenge", &ch);
                }
                let players = self.state.status_players();
                let reply = build_status_response(&info, &players);
                let _ = self.transport.send_to(&reply, from);
            }
            ServerOobRequest::GetChallenge { .. } => {
                if let Some(challenge) = self.challenges.issue(from, now) {
                    let reply = build_challenge_response(challenge, false);
                    let _ = self.transport.send_to(&reply, from);
                }
            }
            ServerOobRequest::Connect(userinfo) => {
                self.handle_direct_connect(userinfo, from, now);
            }
            ServerOobRequest::Rcon { password, command } => {
                match self.rcon_guard.check(
                    from.ip(),
                    &self.state.config.rcon_password,
                    &password,
                    now,
                ) {
                    RconVerdict::Allowed => {
                        tracing::info!(%from, command = %command, "rcon command executed");
                        self.state.rcon_redirect = Some(String::new());
                        let mut output = self.execute_console_command(&command, now);
                        let redirected = self.state.rcon_redirect.take().unwrap_or_default();
                        if !redirected.is_empty() {
                            output.push_str(&redirected);
                        }
                        for chunk in chunk_rcon_output(&output, MAX_RCON_CHUNK_BYTES) {
                            let reply = build_oob_print_reply(chunk);
                            let _ = self.transport.send_to(&reply, from);
                        }
                    }
                    RconVerdict::Denied(msg) => {
                        let reply = build_oob_print_reply(msg);
                        let _ = self.transport.send_to(&reply, from);
                    }
                    RconVerdict::RateLimited => {}
                }
            }
            ServerOobRequest::Disconnect | ServerOobRequest::Unknown { .. } => {}
        }
    }

    fn handle_direct_connect(&mut self, mut userinfo: InfoString, from: SocketAddr, now: Instant) {
        // 0. Validate raw InfoString structure and length (#66).
        if !InfoString::validate(&userinfo.to_wire_string()) {
            let reply = build_oob_print_reply("Invalid userinfo.\n");
            let _ = self.transport.send_to(&reply, from);
            return;
        }

        // 1. Validate protocol version.
        let protocol = userinfo
            .get("protocol")
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(0);
        if protocol != PROTOCOL_VERSION {
            let reply = build_oob_error_dialog(&format!(
                "Server uses protocol version {PROTOCOL_VERSION} (yours is {protocol})."
            ));
            let _ = self.transport.send_to(&reply, from);
            return;
        }

        // 2. Verify challenge token (consumed on first verification to block replay, #66).
        let challenge = userinfo
            .get("challenge")
            .and_then(|v| v.trim().parse::<i32>().ok())
            .unwrap_or(0);
        if !self.challenges.verify(from, challenge, now) {
            let reply = build_oob_print_reply("No or bad challenge for address.\n");
            let _ = self.transport.send_to(&reply, from);
            return;
        }

        // 3. Native-mode legacy client gate (#50, plan §3.3):
        //    Reject clients without the `etgold` userinfo key using `print\n[err_dialog]<msg>\n`.
        //    NEVER use `[err_update]` or `[err_prot]`.
        if self.state.mode == EtGoldServerMode::Native && parse_userinfo_etgold(&userinfo).is_none()
        {
            let reply = build_oob_error_dialog(&self.state.effective_etgold_message);
            let _ = self.transport.send_to(&reply, from);
            tracing::info!(%from, "rejected legacy client on Native server with [err_dialog]");
            return;
        }

        // 4. Validate `g_password` and check `sv_privatePassword` (#69).
        let provided_password = userinfo.get("password").unwrap_or("");
        let has_private_password = !self.state.config.sv_private_password.is_empty()
            && provided_password == self.state.config.sv_private_password;
        if !self.state.config.g_password.is_empty()
            && provided_password != self.state.config.g_password
            && !has_private_password
        {
            let reply = build_oob_print_reply("Invalid password\n");
            let _ = self.transport.send_to(&reply, from);
            return;
        }

        // 5. Parse client `qport` and strip/replace server-owned `ip` key (rejecting on overflow
        //    so a ~1024 B userinfo cannot omit or spoof `ip`, #66).
        let qport = userinfo
            .get("qport")
            .and_then(|v| v.trim().parse::<i32>().ok())
            .map(|v| v as u16)
            .unwrap_or(0);
        userinfo.remove("ip");
        if userinfo.set("ip", &from.to_string()).is_err() {
            let reply = build_oob_print_reply("Userinfo string too long.\n");
            let _ = self.transport.send_to(&reply, from);
            return;
        }

        // 6. Reuse an active (non-Free, non-Zombie) slot for same `(addr, qport)`, enforce
        //    `sv_maxClientsPerIp`, or allocate a free slot honoring `sv_privateClients` (#66, #69).
        let max_clients = self.state.effective_max_clients();
        let existing_slot = self
            .state
            .clients
            .iter()
            .take(max_clients)
            .position(|slot| {
                slot.as_ref().is_some_and(|c| {
                    c.addr == from
                        && c.netchan.qport == qport
                        && !matches!(c.state, ClientSlotState::Free | ClientSlotState::Zombie)
                })
            });

        if existing_slot.is_none() && self.state.config.sv_max_clients_per_ip > 0 {
            let ip_count = self
                .state
                .clients
                .iter()
                .take(max_clients)
                .filter(|slot| {
                    slot.as_ref().is_some_and(|c| {
                        c.addr.ip() == from.ip()
                            && matches!(
                                c.state,
                                ClientSlotState::Connected
                                    | ClientSlotState::Primed
                                    | ClientSlotState::Active
                            )
                    })
                })
                .count();
            if ip_count >= self.state.config.sv_max_clients_per_ip {
                let reply = build_oob_print_reply("Too many connections from your IP address.\n");
                let _ = self.transport.send_to(&reply, from);
                return;
            }
        }

        let private_slots = self.state.config.sv_private_clients.min(max_clients);
        let start_slot = if has_private_password {
            0
        } else {
            private_slots
        };
        let slot_idx = match existing_slot {
            Some(idx) => {
                if self.game_initialized {
                    let _ = self
                        .hosts
                        .active_mut()
                        .client_disconnect(idx as i32, &mut self.state);
                }
                idx
            }
            None => {
                let found = self
                    .state
                    .clients
                    .iter()
                    .enumerate()
                    .take(max_clients)
                    .skip(start_slot)
                    .find_map(|(idx, slot)| {
                        slot.as_ref()
                            .is_none_or(|c| c.state == ClientSlotState::Free)
                            .then_some(idx)
                    });
                match found {
                    Some(idx) => idx,
                    None => {
                        let reply = build_oob_print_reply("Server is full.\n");
                        let _ = self.transport.send_to(&reply, from);
                        return;
                    }
                }
            }
        };

        let mut client =
            ServerClient::new_connected(slot_idx, from, qport, challenge, userinfo, now);
        client.update_rate_from_userinfo(self.state.config.sv_max_rate);
        client.pure_verified = !self.state.config.sv_pure;
        self.state.clients[slot_idx] = Some(client);

        // Ask the game module whether this client may join (`GAME_CLIENT_CONNECT`).
        match self.hosts.active_mut().client_connect(
            slot_idx as i32,
            existing_slot.is_none(),
            false,
            &mut self.state,
        ) {
            Ok(None) => {
                let _ = self.transport.send_to(&build_connect_response(), from);
                tracing::info!(client_num = slot_idx, %from, "client connected");
            }
            Ok(Some(reject_reason)) => {
                self.state.clients[slot_idx] = None;
                let reply = build_oob_error_dialog(&reject_reason);
                let _ = self.transport.send_to(&reply, from);
            }
            Err(err) => {
                self.state.clients[slot_idx] = None;
                tracing::error!(%err, "GAME_CLIENT_CONNECT failed");
            }
        }
    }

    fn handle_client_packet(&mut self, datagram: &[u8], from: SocketAddr, now: Instant) {
        if datagram.len() < 6 {
            return;
        }
        let qport = u16::from_le_bytes([datagram[4], datagram[5]]);
        let Some(slot_idx) = self.state.clients.iter().position(|slot| {
            slot.as_ref().is_some_and(|c| {
                c.addr == from
                    && c.netchan.qport == qport
                    && !matches!(c.state, ClientSlotState::Free | ClientSlotState::Zombie)
            })
        }) else {
            return;
        };

        let mut reassembled = Vec::new();
        let (challenge, profile, gamestate_already_sent) = {
            let Some(client) = self.state.clients[slot_idx].as_mut() else {
                return;
            };
            client.last_packet_at = now;
            match client.netchan.process_into(datagram, &mut reassembled) {
                Ok(Some(_hdr)) => (client.challenge, client.profile, client.gamestate_sent),
                Ok(None) => return,
                Err(err) => {
                    tracing::debug!(client_num = slot_idx, %from, %err, "netchan rejected client datagram");
                    return;
                }
            }
        };

        let parsed = {
            let Some(client) = self.state.clients[slot_idx].as_ref() else {
                return;
            };
            parse_client_message(
                &mut reassembled,
                challenge,
                self.state.checksum_feed,
                profile,
                |seq| client.server_command_bytes(seq),
            )
        };
        let msg = match parsed {
            Ok(m) => m,
            Err(err) => {
                tracing::debug!(
                    client_num = slot_idx,
                    %from,
                    %err,
                    "ignored invalid client message"
                );
                return;
            }
        };

        let mut new_commands = Vec::new();
        let (command_jump_too_large, ping_update) = {
            let Some(client) = self.state.clients[slot_idx].as_mut() else {
                return;
            };
            if !client.update_reliable_acknowledge(msg.reliable_acknowledge) {
                tracing::debug!(
                    client_num = slot_idx,
                    %from,
                    ack = msg.reliable_acknowledge,
                    seq = client.reliable_sequence,
                    "ignored client packet with out-of-range reliable_acknowledge"
                );
                return;
            }
            let ping_update = client.update_ping_from_ack(msg.message_acknowledge, now);
            client.force_no_delta = msg.explicit_no_delta;
            if msg.explicit_no_delta {
                client.delta_message = -1;
            } else if msg.delta_move {
                client.delta_message = msg.message_acknowledge;
            }
            client.last_server_id = msg.server_id;

            let mut jump_too_large = false;
            let mut raw_iter = msg.reliable_command_bytes.into_iter();
            for (seq, cmd) in msg.reliable_commands {
                let raw = raw_iter
                    .next()
                    .map(|(_, bytes)| bytes)
                    .unwrap_or_else(|| cmd.as_bytes().to_vec());
                if client.is_client_command_jump_too_large(seq) {
                    jump_too_large = true;
                    break;
                }
                if client.record_client_command(seq, raw) {
                    new_commands.push(cmd);
                }
            }
            (jump_too_large, ping_update)
        };

        if let Some(ping_ms) = ping_update {
            self.hosts
                .active_mut()
                .set_client_ping(slot_idx as i32, ping_ms);
        }

        if command_jump_too_large {
            self.drop_client_slot(slot_idx, "Client command overflow", now);
            return;
        }

        let stale_server_id = msg.server_id != self.state.server_id;
        // Send initial gamestate if not yet sent, or rate-limit resends on stale `server_id` (#66).
        if !gamestate_already_sent {
            self.send_gamestate_to_client(slot_idx, now);
        } else if stale_server_id {
            let can_resend = self.state.clients[slot_idx].as_ref().is_some_and(|c| {
                !c.has_unsent_fragments() && c.can_resend_gamestate(now, GAMESTATE_RESEND_INTERVAL)
            });
            if can_resend {
                self.send_gamestate_to_client(slot_idx, now);
            }
        }

        for cmd in new_commands {
            if !self.is_client_slot_live_and_undropped(slot_idx) {
                break;
            }
            self.execute_client_command(slot_idx, &cmd, stale_server_id, now);
        }

        // Skip stale-map `usercmds` and stop processing if client disconnected / was dropped (#66).
        if stale_server_id || !self.is_client_slot_live_and_undropped(slot_idx) {
            return;
        }

        // Feed incoming usercmds into the game host (`GAME_CLIENT_THINK`).
        if !msg.usercmds.is_empty() {
            let is_active_or_primed = self.state.clients[slot_idx].as_ref().is_some_and(|c| {
                matches!(c.state, ClientSlotState::Primed | ClientSlotState::Active)
                    && c.pure_verified
            });
            if is_active_or_primed {
                let mut enter_game = false;
                if let Some(client) = self.state.clients[slot_idx].as_mut()
                    && client.state == ClientSlotState::Primed
                {
                    client.state = ClientSlotState::Active;
                    enter_game = true;
                }
                if enter_game {
                    let _ = self
                        .hosts
                        .active_mut()
                        .client_begin(slot_idx as i32, &mut self.state);
                }
                // ET:Legacy `SV_UserMove`: skip cmds newer than the packet's last one (from
                // before a map_restart) and cmds already executed (the `cl_packetdup` resends,
                // and the `serverTime 0` cmds a client sends before its first snapshot).
                let newest_time = msg.usercmds.last().map_or(0, |c| c.server_time);
                for mut cmd in msg.usercmds {
                    if !self.is_client_slot_live_and_undropped(slot_idx) {
                        break;
                    }
                    let last_time = self.state.clients[slot_idx]
                        .as_ref()
                        .map_or(0, |c| c.last_raw_usercmd_time);
                    if cmd.server_time > newest_time || cmd.server_time <= last_time {
                        continue;
                    }
                    let raw_time = cmd.server_time;
                    if self.state.mode == EtGoldServerMode::Native {
                        let level_time_ms = self.state.level_time_ms;
                        let verdict = self.state.clients[slot_idx]
                            .as_mut()
                            .map(|c| c.timing_guard.validate_usercmd(&cmd, level_time_ms));
                        match verdict {
                            Some(CommandTimingVerdict::Accept {
                                effective_server_time,
                                ..
                            }) => {
                                cmd.server_time = effective_server_time;
                            }
                            Some(CommandTimingVerdict::RateLimited) => continue,
                            Some(CommandTimingVerdict::DropViolation(reason)) => {
                                tracing::warn!(
                                    client_num = slot_idx,
                                    %from,
                                    reason = %reason,
                                    "dropping client for hard command timing violation"
                                );
                                self.state.pending_drops.push((slot_idx, reason));
                                break;
                            }
                            None => break,
                        }
                    }
                    if let Some(client) = self.state.clients[slot_idx].as_mut() {
                        client.last_usercmd = cmd;
                        client.last_raw_usercmd_time = raw_time;
                    }
                    let _ = self
                        .hosts
                        .active_mut()
                        .client_think(slot_idx as i32, &mut self.state);
                }
            }
        }
    }

    fn send_gamestate_to_client(&mut self, slot_idx: usize, now: Instant) {
        let sent = {
            let Some(client) = self.state.clients[slot_idx].as_mut() else {
                return;
            };
            let outgoing_seq = client.netchan.outgoing_sequence;
            let gs = self.state.world.build_gamestate(
                slot_idx as i32,
                client.reliable_sequence,
                self.state.checksum_feed,
            );
            match client.build_paced_outbound_datagram(
                Some(&gs),
                None,
                None,
                self.state.world.baselines(),
                now,
            ) {
                Ok(first) => {
                    client.mark_gamestate_sent(outgoing_seq, now);
                    Some((client.addr, first))
                }
                Err(err) => {
                    tracing::warn!(client_num = slot_idx, %err, "failed to build gamestate datagram");
                    None
                }
            }
        };
        if let Some((addr, dgram)) = sent {
            let _ = self.transport.send_to(&dgram, addr);
        }
    }

    fn execute_client_command(
        &mut self,
        slot_idx: usize,
        raw_cmd: &str,
        stale_server_id: bool,
        now: Instant,
    ) {
        let args = CmdArgs::tokenize(raw_cmd);
        let cmd = args.argv(0);
        if cmd.is_empty() {
            return;
        }

        if cmd.eq_ignore_ascii_case("disconnect") {
            let _ = self.drop_client_slot(slot_idx, "disconnected", now);
            return;
        }

        if cmd.eq_ignore_ascii_case("cp") {
            if !self.state.config.sv_pure {
                if let Some(c) = self.state.clients[slot_idx].as_mut() {
                    c.pure_verified = true;
                }
                return;
            }
            match self
                .state
                .pure_manifest
                .verify_cp_command(raw_cmd, self.state.server_id)
            {
                PureVerifyResult::Valid => {
                    if let Some(c) = self.state.clients[slot_idx].as_mut() {
                        c.pure_verified = true;
                    }
                }
                PureVerifyResult::StaleServerId { .. } => {}
                PureVerifyResult::Invalid(reason) => {
                    self.state.pending_drops.push((slot_idx, reason));
                }
            }
            return;
        }

        if cmd.eq_ignore_ascii_case("download") && args.argc() >= 2 {
            let requested = args.argv(1);
            let client_www = self.state.clients[slot_idx]
                .as_ref()
                .is_some_and(ServerClient::www_download_enabled);
            let dl = ClientDownload::begin(
                requested,
                &self.state.pure_manifest,
                self.state.config.sv_allow_download,
                self.state.config.sv_www_download,
                &self.state.config.sv_www_base_url,
                self.state.config.sv_www_dl_disconnected,
                &self.state.config.sv_www_fallback_url,
                client_www,
            );
            if let Some(client) = self.state.clients[slot_idx].as_mut() {
                client.download = Some(dl);
            }
            return;
        }

        if cmd.eq_ignore_ascii_case("nextdl") && args.argc() >= 2 {
            if let Ok(block) = args.argv(1).parse::<u16>()
                && let Some(Some(client)) = self.state.clients.get_mut(slot_idx)
                && let Some(dl) = client.download.as_mut()
            {
                dl.ack_block(block);
                if dl.is_udp_complete() {
                    client.download = None;
                }
            }
            return;
        }

        if cmd.eq_ignore_ascii_case("wwwdl") {
            let subcmd = args.argv(1);
            let action = self.state.clients[slot_idx]
                .as_mut()
                .and_then(|c| c.download.as_mut())
                .map_or(WwwdlAction::Ignored, |dl| {
                    dl.handle_wwwdl(subcmd, self.state.config.sv_allow_download)
                });
            match action {
                WwwdlAction::Continue | WwwdlAction::Ignored => {}
                WwwdlAction::ClearDownload => {
                    if let Some(client) = self.state.clients[slot_idx].as_mut() {
                        client.download = None;
                    }
                }
                WwwdlAction::Disconnect(reason) => {
                    let _ = self.drop_client_slot(slot_idx, reason, now);
                }
            }
            return;
        }

        if cmd.eq_ignore_ascii_case("stopdl") || cmd.eq_ignore_ascii_case("donedl") {
            let had_download = self.state.clients[slot_idx]
                .as_mut()
                .is_some_and(|client| client.download.take().is_some());
            if cmd.eq_ignore_ascii_case("donedl") {
                let can_send = had_download
                    || self.state.clients[slot_idx].as_ref().is_some_and(|c| {
                        !c.has_unsent_fragments()
                            && c.can_resend_gamestate(now, GAMESTATE_RESEND_INTERVAL)
                    });
                if can_send {
                    self.send_gamestate_to_client(slot_idx, now);
                }
            }
            return;
        }

        // Ignore stale-map `userinfo` and game commands until the client matches `server_id` (#66).
        if stale_server_id {
            return;
        }

        if cmd.eq_ignore_ascii_case("userinfo") && args.argc() >= 2 {
            let raw_info = args.argv(1);
            if !InfoString::validate(raw_info) {
                tracing::debug!(client_num = slot_idx, "rejected malformed client userinfo");
                return;
            }
            let mut new_info = InfoString::parse(raw_info);
            new_info.remove("ip");
            let should_notify = {
                let Some(client) = self.state.clients[slot_idx].as_mut() else {
                    return;
                };
                if new_info.set("ip", &client.addr.to_string()).is_err() {
                    tracing::debug!(
                        client_num = slot_idx,
                        "rejected oversized client userinfo after adding server ip"
                    );
                    return;
                }
                client.userinfo = new_info;
                client.etgold_info = parse_userinfo_etgold(&client.userinfo);
                client.update_rate_from_userinfo(self.state.config.sv_max_rate);
                let throttled = client.last_userinfo_broadcast_at.is_some_and(|prev| {
                    now.saturating_duration_since(prev) < USERINFO_MIN_INTERVAL
                });
                if throttled {
                    false
                } else {
                    client.last_userinfo_broadcast_at = Some(now);
                    true
                }
            };
            if should_notify {
                let _ = self
                    .hosts
                    .active_mut()
                    .client_userinfo_changed(slot_idx as i32, &mut self.state);
            }
            return;
        }

        if cmd.eq_ignore_ascii_case("say")
            || cmd.eq_ignore_ascii_case("say_team")
            || cmd.eq_ignore_ascii_case("say_buddy")
        {
            let throttled = self.state.clients[slot_idx].as_mut().is_some_and(|client| {
                let too_fast = client
                    .last_say_at
                    .is_some_and(|prev| now.saturating_duration_since(prev) < SAY_MIN_INTERVAL);
                if !too_fast {
                    client.last_say_at = Some(now);
                }
                too_fast
            });
            if throttled {
                return;
            }
        }

        // Forward game-level client command to `GAME_CLIENT_COMMAND`.
        self.state.cmd_args = args;
        let _ = self
            .hosts
            .active_mut()
            .client_command(slot_idx as i32, &mut self.state);
    }

    fn process_pending_drops(&mut self, now: Instant) {
        let drops = std::mem::take(&mut self.state.pending_drops);
        for (slot_idx, reason) in drops {
            let _ = self.drop_client_slot(slot_idx, &reason, now);
        }
    }

    /// Restart the active map in place (`SV_MapRestart_f`): shut down and re-initialize the
    /// active game host with `restart = true`, toggle `SNAPFLAG_SERVERCOUNT`, broadcast
    /// `map_restart`, and re-register connected clients without forcing them to reload the BSP.
    fn perform_map_restart(&mut self, now: Instant) -> Result<(), ServerError> {
        if !self.game_initialized {
            return Ok(());
        }
        self.last_restart_frame = Some(self.frame_count);
        tracing::info!(
            map = %self.state.world.map_name,
            level_time = self.state.level_time_ms,
            gamestate = self.state.cvars.get_i32("gamestate").unwrap_or(-1),
            "restarting map in place (map_restart)"
        );
        self.hosts.active_mut().shutdown(true, &mut self.state);
        self.game_initialized = false;
        let open_handles: Vec<i32> = self.state.open_files.keys().copied().collect();
        for handle in open_handles {
            self.state.fs_close(handle);
        }

        self.state.snap_flag_server_bit ^= SNAPFLAG_SERVERCOUNT;
        self.state.fatal_game_error = None;
        self.state.tag_files.clear();
        self.state.sounds.clear();
        self.state.world.reset_entity_tokens();
        // Clear any linked entity colliders left over from before `map_restart` (`SV_ClearWorld`).
        for ent_num in 0..self.state.config.max_entities as i32 {
            self.state.world.collision_mut().unlink_entity(ent_num);
        }

        self.hosts.active_mut().init(
            self.state.level_time_ms,
            self.state.checksum_feed,
            true,
            &mut self.state,
        )?;
        self.game_initialized = true;

        // Standard ET:Legacy 6-frame settle after `GAME_INIT(..., restart = qtrue)` so
        // world entities and spawn points finish initializing before re-attaching clients.
        for _ in 0..6 {
            self.state.level_time_ms = self.state.level_time_ms.saturating_add(100);
            self.hosts
                .active_mut()
                .run_frame(self.state.level_time_ms, &mut self.state)?;
        }
        // Populate static entity baselines (`SV_CreateBaseline`) after map-restart settle frames (#64).
        let baseline_entities = self.hosts.active().snapshot_entities();
        self.state.world.populate_baselines(&baseline_entities);

        self.state.send_server_command(-1, "map_restart");

        let mut reattach = Vec::new();
        for (slot_idx, slot) in self.state.clients.iter_mut().enumerate() {
            if let Some(client) = slot.as_mut()
                && matches!(
                    client.state,
                    ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active
                )
            {
                let was_active = client.state == ClientSlotState::Active;
                client.delta_message = -1;
                client.force_no_delta = true;
                client.last_raw_usercmd_time = 0;
                reattach.push((slot_idx, was_active));
            }
        }

        for (slot_idx, was_active) in reattach {
            match self.hosts.active_mut().client_connect(
                slot_idx as i32,
                false,
                false,
                &mut self.state,
            ) {
                Ok(None) => {
                    if was_active {
                        let _ = self
                            .hosts
                            .active_mut()
                            .client_begin(slot_idx as i32, &mut self.state);
                    }
                }
                Ok(Some(reason)) => {
                    if let Some(client) = self.state.clients[slot_idx].as_mut() {
                        let addr = client.addr;
                        for dgram in client.drop_with_reason(&reason, now) {
                            let _ = self.transport.send_to(&dgram, addr);
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        client_num = slot_idx,
                        %err,
                        "GAME_CLIENT_CONNECT failed after map_restart"
                    );
                }
            }
        }

        Ok(())
    }

    /// Execute any console commands queued by `vstr`, `exec`, or the active game host.
    pub fn drain_pending_console_commands(&mut self, now: Instant) {
        self.process_pending_console_commands(now);
    }

    fn process_pending_console_commands(&mut self, now: Instant) {
        const MAX_PENDING_PER_TICK: usize = 256;
        for _ in 0..MAX_PENDING_PER_TICK {
            let Some(cmd) = self.state.pending_console_cmds.pop_front() else {
                break;
            };
            let output = self.execute_console_command(&cmd, now);
            let trimmed = output.trim();
            if trimmed.starts_with("Unknown command") || trimmed.starts_with("Failed") {
                tracing::warn!(cmd = %cmd, output = %trimmed, "queued console command failed");
            } else if !trimmed.is_empty() {
                tracing::debug!(cmd = %cmd, output = %trimmed, "executed queued console command");
            }
        }
    }

    fn expire_zombies_and_timeouts(&mut self, now: Instant) {
        let client_timeout = self.state.config.client_timeout;
        let zombie_timeout = self.state.config.zombie_timeout;
        let mut timed_out = Vec::new();

        for (idx, slot) in self.state.clients.iter_mut().enumerate() {
            let Some(client) = slot.as_mut() else {
                continue;
            };
            match client.state {
                ClientSlotState::Zombie => {
                    if client
                        .zombie_since
                        .is_some_and(|t| now.saturating_duration_since(t) >= zombie_timeout)
                    {
                        *slot = None;
                    }
                }
                ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active => {
                    if now.saturating_duration_since(client.last_packet_at) >= client_timeout {
                        timed_out.push(idx);
                    }
                }
                ClientSlotState::Free => {
                    *slot = None;
                }
            }
        }

        for idx in timed_out {
            self.state.pending_drops.push((idx, "Timed out".to_owned()));
        }
        self.process_pending_drops(now);
    }

    fn record_demo_frame(&mut self) {
        if self.state.active_client_count() == 0 {
            return;
        }
        let players = self
            .state
            .clients
            .iter()
            .flatten()
            .filter(|c| c.state == ClientSlotState::Active)
            .map(|c| self.hosts.active().client_player_state(c.client_num as i32))
            .collect();
        let entities = self.hosts.active().snapshot_entities();
        self.demo_buffer.push_frame(ServerDemoFrame {
            server_time_ms: self.state.level_time_ms,
            players,
            entities,
        });
    }

    fn send_client_messages(&mut self, now: Instant) {
        let has_snapshot_clients = self.state.clients.iter().flatten().any(|c| {
            matches!(c.state, ClientSlotState::Primed | ClientSlotState::Active)
                && !c.has_unsent_fragments()
        });
        let baselines: BTreeMap<u16, _> = self.state.world.baselines().clone();
        let snapshot_entries = if has_snapshot_clients {
            self.hosts.active().snapshot_entities_with_meta()
        } else {
            Vec::new()
        };

        for slot_idx in 0..self.state.clients.len() {
            // 1. Drain any staged paced Netchan fragments first per client rate budget (#66).
            let fragment_to_send = {
                let Some(client) = self.state.clients[slot_idx].as_mut() else {
                    continue;
                };
                if !matches!(
                    client.state,
                    ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active
                ) {
                    continue;
                }
                if client.has_unsent_fragments() {
                    let next = client.poll_next_fragment(now).map(|d| (client.addr, d));
                    Some((next, client.has_unsent_fragments()))
                } else {
                    None
                }
            };
            if let Some((maybe_dgram, still_has_fragments)) = fragment_to_send {
                if let Some((addr, dgram)) = maybe_dgram {
                    let _ = self.transport.send_to(&dgram, addr);
                }
                if still_has_fragments {
                    continue;
                }
            }

            let Some((client_state, client_profile, outgoing_seq, reliable_seq)) =
                self.state.clients[slot_idx].as_ref().and_then(|c| {
                    matches!(c.state, ClientSlotState::Primed | ClientSlotState::Active).then_some(
                        (
                            c.state,
                            c.profile,
                            c.netchan.outgoing_sequence,
                            c.reliable_sequence,
                        ),
                    )
                })
            else {
                continue;
            };

            // 2. Poll active `.pk3` download transfer (#65).
            let dl_msg: Option<DownloadMessage> = {
                let Some(client) = self.state.clients[slot_idx].as_mut() else {
                    continue;
                };
                let msg = client
                    .download
                    .as_mut()
                    .and_then(|dl| dl.next_message_at(now));
                if client
                    .download
                    .as_ref()
                    .is_some_and(ClientDownload::is_udp_complete)
                {
                    client.download = None;
                }
                msg
            };

            // 3. Emit snapshots for BOTH `Active` and `Primed` clients when no download block
            //    is being streamed (`SNAPFLAG_NOT_ACTIVE` for `Primed`), honoring `SVF_*`,
            //    bmodel AABB PVS, `GAME_SNAPSHOT_CALLBACK_EXT`, `ps.client_num`, and the 256-entity
            //    Classic snapshot cap (#64, #69).
            let snap = if dl_msg.is_none() {
                let ps = self.hosts.active().client_player_state(slot_idx as i32);
                if let Some(client) = self.state.clients[slot_idx].as_mut() {
                    // `PERS_SCORE = 0` in `persEnum_t` (#69).
                    client.score = i32::from(ps.persistant[0]);
                }
                let view_client_num = ps.client_num;
                let (view_cluster, view_area, area_mask) = {
                    let world = self.state.world.collision();
                    let leaf = world.point_leafnum(ps.origin);
                    let cluster = world.leaf_cluster(leaf);
                    let area = world.leaf_area(leaf);
                    let mut mask = vec![0u8; MAX_MAP_AREA_BYTES];
                    let mask_len = world.write_area_bits(area, &mut mask);
                    mask.truncate(mask_len.max(1));
                    (cluster, area, mask)
                };

                let classic_cap = matches!(
                    client_profile,
                    ProtocolProfile::Et260b | ProtocolProfile::EtLegacy
                );
                let max_snap_entities = if classic_cap {
                    MAX_SNAPSHOT_ENTITIES
                } else {
                    usize::MAX
                };
                let mut visible_entities =
                    Vec::with_capacity(snapshot_entries.len().min(MAX_SNAPSHOT_ENTITIES));
                for entry in &snapshot_entries {
                    if (entry.sv_flags & SVF_NOCLIENT) != 0 {
                        continue;
                    }
                    if entry.entity.number == view_client_num {
                        continue;
                    }
                    if (entry.sv_flags & SVF_SINGLECLIENT) != 0
                        && entry.single_client != view_client_num
                    {
                        continue;
                    }
                    if (entry.sv_flags & SVF_NOTSINGLECLIENT) != 0
                        && entry.single_client == view_client_num
                    {
                        continue;
                    }
                    if (entry.sv_flags & SVF_CLIENTMASK) != 0 {
                        let mask = if entry.client_mask != 0 {
                            entry.client_mask
                        } else {
                            u64::from(entry.single_client as u32)
                        };
                        if !(0..64).contains(&view_client_num)
                            || (mask & (1u64 << view_client_num)) == 0
                        {
                            continue;
                        }
                    }
                    if (entry.sv_flags & SVF_BROADCAST) == 0
                        && !entry_visible_in_pvs(
                            self.state.world.collision(),
                            ps.origin,
                            view_cluster,
                            view_area,
                            entry,
                        )
                    {
                        continue;
                    }
                    if entry.snapshot_callback
                        && !self.hosts.active_mut().snapshot_callback_ext(
                            entry.entity.number,
                            view_client_num,
                            slot_idx as i32,
                            &mut self.state,
                        )
                    {
                        continue;
                    }
                    visible_entities.push(entry.entity);
                    if visible_entities.len() >= max_snap_entities {
                        break;
                    }
                }

                let mut snap_flags = self.state.snap_flag_server_bit;
                if client_state == ClientSlotState::Primed {
                    snap_flags |= SNAPFLAG_NOT_ACTIVE;
                }

                Some(Snapshot {
                    server_time: self.state.level_time_ms,
                    message_num: outgoing_seq,
                    delta_num: -1,
                    snap_flags,
                    area_mask,
                    player_state: ps,
                    entities: visible_entities,
                    server_command_num: reliable_seq,
                    valid: true,
                })
            } else {
                None
            };

            let Some(client) = self.state.clients[slot_idx].as_mut() else {
                continue;
            };
            if !matches!(
                client.state,
                ClientSlotState::Primed | ClientSlotState::Active
            ) {
                continue;
            }
            if dl_msg.is_none()
                && snap.is_none()
                && client.reliable_sent == client.reliable_sequence
            {
                continue;
            }

            let addr = client.addr;
            let debug_info = (self.frame_count.is_multiple_of(20)).then(|| {
                snap.as_ref().map(|s| {
                    (
                        s.player_state.command_time,
                        s.player_state.pm_type,
                        s.player_state.pm_flags,
                        s.player_state.stats[0],
                        s.player_state.persistant[3],
                        s.player_state.origin,
                        s.entities.len(),
                        client.last_raw_usercmd_time,
                        client.netchan.outgoing_sequence,
                        client.delta_message,
                        client.reliable_sequence,
                        client.reliable_acknowledge,
                    )
                })
            });
            match client.build_paced_outbound_datagram(None, dl_msg.as_ref(), snap, &baselines, now)
            {
                Ok(dgram) => {
                    let has_more_fragments = client.has_unsent_fragments();
                    if let Some(Some((
                        cmd_time,
                        pm_type,
                        pm_flags,
                        health,
                        team,
                        origin,
                        ents,
                        last_ucmd,
                        out_seq,
                        delta_msg,
                        rel_seq,
                        rel_ack,
                    ))) = debug_info
                    {
                        tracing::debug!(
                            client_num = slot_idx,
                            level_time = self.state.level_time_ms,
                            cmd_time,
                            pm_type,
                            pm_flags,
                            health,
                            team,
                            origin = ?origin.to_array(),
                            last_ucmd,
                            out_seq,
                            delta_msg,
                            rel_seq,
                            rel_ack,
                            ents,
                            fragmented = has_more_fragments,
                            "snapshot heartbeat"
                        );
                    }
                    let _ = self.transport.send_to(&dgram, addr);
                }
                Err(err) => {
                    tracing::warn!(
                        client_num = slot_idx,
                        %addr,
                        %err,
                        "failed to build outbound snapshot datagram"
                    );
                }
            }
        }
    }
}

/// Evaluate BSP leaf-cluster PVS and area-portal visibility across an entity's world AABB
/// (`absmin..absmax`), falling back to `in_pvs(view_origin, entity.pos.tr_base)` for point
/// entities or empty leaf lists (#64).
fn entry_visible_in_pvs(
    world: &dyn CollisionWorld,
    view_origin: Vec3,
    view_cluster: i32,
    view_area: i32,
    entry: &SnapshotEntityEntry,
) -> bool {
    let valid_aabb = entry.absmin.x < entry.absmax.x
        && entry.absmin.y < entry.absmax.y
        && entry.absmin.z < entry.absmax.z;
    if !valid_aabb {
        return world.in_pvs(view_origin, entry.entity.pos.tr_base);
    }
    let leaves = world.box_leafnums(entry.absmin, entry.absmax, 128);
    if leaves.is_empty() {
        return world.in_pvs(view_origin, entry.entity.pos.tr_base);
    }
    if let Some(pvs) = world.cluster_pvs(view_cluster) {
        leaves.into_iter().any(|leaf| {
            let cluster = world.leaf_cluster(leaf);
            if cluster < 0 {
                return false;
            }
            let area = world.leaf_area(leaf);
            if view_area >= 0 && area >= 0 && !world.areas_connected(view_area, area) {
                return false;
            }
            let byte_idx = (cluster as usize) >> 3;
            let bit = 1u8 << ((cluster as usize) & 7);
            pvs.get(byte_idx).is_some_and(|&b| (b & bit) != 0)
        })
    } else {
        leaves.into_iter().any(|leaf| {
            let area = world.leaf_area(leaf);
            view_area < 0 || area < 0 || world.areas_connected(view_area, area)
        })
    }
}

/// Split RCON output text into chunks of at most `max_bytes` UTF-8 bytes so every OOB `print\n`
/// UDP datagram stays `<= 1300` bytes (`SV_FlushRedirect`, #67).
fn chunk_rcon_output(text: &str, max_bytes: usize) -> Vec<&str> {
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

/// Synchronize engine-owned [`ServerConfig`] fields when a matching cvar changes.
///
/// Returns `true` if master server configuration (`dedicated` or `sv_master1..5`) changed.
fn sync_server_config_cvar(config: &mut ServerConfig, name: &str, value: &str) -> bool {
    let mut master_changed = false;
    if name.eq_ignore_ascii_case("sv_hostname") {
        config.hostname = value.to_owned();
    } else if name.eq_ignore_ascii_case("sv_maxclients") {
        if let Ok(n) = value.trim().parse::<usize>() {
            config.max_clients = n;
        }
    } else if name.eq_ignore_ascii_case("sv_maxClientsPerIp") {
        if let Ok(n) = value.trim().parse::<usize>() {
            config.sv_max_clients_per_ip = n;
        }
    } else if name.eq_ignore_ascii_case("sv_privateClients") {
        if let Ok(n) = value.trim().parse::<usize>() {
            config.sv_private_clients = n;
        }
    } else if name.eq_ignore_ascii_case("sv_privatePassword") {
        config.sv_private_password = value.to_owned();
    } else if name.eq_ignore_ascii_case("g_password") {
        config.g_password = value.to_owned();
    } else if name.eq_ignore_ascii_case("g_gametype") {
        if let Ok(n) = value.trim().parse::<i32>() {
            config.gametype = n;
        }
    } else if name.eq_ignore_ascii_case("sv_fps") {
        if let Ok(n) = value.trim().parse::<u32>() {
            config.sv_fps = n;
        }
    } else if name.eq_ignore_ascii_case("sv_pure") {
        config.sv_pure = value.trim() != "0";
    } else if name.eq_ignore_ascii_case("sv_allowDownload") {
        config.sv_allow_download = value.trim() != "0";
    } else if name.eq_ignore_ascii_case("sv_wwwDownload") {
        config.sv_www_download = value.trim() != "0";
    } else if name.eq_ignore_ascii_case("sv_wwwBaseURL") {
        config.sv_www_base_url = value.to_owned();
    } else if name.eq_ignore_ascii_case("sv_wwwDlDisconnected") {
        config.sv_www_dl_disconnected = value.trim() != "0";
    } else if name.eq_ignore_ascii_case("sv_wwwFallbackURL") {
        config.sv_www_fallback_url = value.to_owned();
    } else if name.eq_ignore_ascii_case("sv_timeout") {
        if let Ok(secs) = value.trim().parse::<u64>() {
            config.client_timeout = Duration::from_secs(secs);
        }
    } else if name.eq_ignore_ascii_case("sv_zombietime") {
        if let Ok(secs) = value.trim().parse::<u64>() {
            config.zombie_timeout = Duration::from_secs(secs);
        }
    } else if name.eq_ignore_ascii_case("sv_maxRate") {
        if let Ok(rate) = value.trim().parse::<u32>() {
            config.sv_max_rate = rate;
        }
    } else if name.eq_ignore_ascii_case("sv_minPing") {
        if let Ok(p) = value.trim().parse::<i32>() {
            config.sv_min_ping = p;
        }
    } else if name.eq_ignore_ascii_case("sv_maxPing") {
        if let Ok(p) = value.trim().parse::<i32>() {
            config.sv_max_ping = p;
        }
    } else if name.eq_ignore_ascii_case("sv_allowAnonymous") {
        config.sv_allow_anonymous = value.trim() != "0";
    } else if name.eq_ignore_ascii_case("rconPassword") {
        config.rcon_password = value.to_owned();
    } else if name.eq_ignore_ascii_case("dedicated") {
        if let Ok(d) = value.trim().parse::<u8>() {
            config.dedicated = d;
            master_changed = true;
        }
    } else if name.eq_ignore_ascii_case("sv_mapRotation") {
        config.map_rotation = value
            .split([' ', ','])
            .filter(|m| !m.is_empty())
            .map(|m| config.descriptor_for_map(m, false, false))
            .collect();
    } else if let Some(slot_str) = name
        .to_ascii_lowercase()
        .strip_prefix("sv_master")
        .map(str::to_owned)
        && let Ok(slot) = slot_str.parse::<usize>()
        && (1..=5).contains(&slot)
    {
        config.set_master_slot(slot, value);
        master_changed = true;
    }
    master_changed
}

fn ext_matches_ci(ext_opt: Option<&str>, target: &str) -> bool {
    ext_opt.is_none()
        || ext_opt.is_some_and(|e| {
            e.trim()
                .trim_start_matches('.')
                .eq_ignore_ascii_case(target)
        })
}

/// Strip a leading `"<norm_dir>/"` prefix so `G_FS_GETFILELIST` returns filenames relative to
/// `dir` (matching id Tech 3 `FS_GetFileList`).
fn strip_dir_prefix<'a>(path: &'a str, norm_dir: &str) -> &'a str {
    if norm_dir.is_empty() {
        return path;
    }
    path.strip_prefix(norm_dir)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(path)
}

/// Extract `<stem>` from a direct single-segment path like `"maps/<stem>.bsp"` or
/// `"scripts/<stem>.arena"`.
fn direct_stem<'a>(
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
fn strip_cfg_line_comment(line: &str) -> &str {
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

/// Build a fallback W:ET / ET:Legacy `.arena` definition for an ETGold World (`.egw`) map whose
/// archive did not bundle a `scripts/<stem>.arena` file, so `qagame`'s `GT_WOLF_MAPVOTE` includes
/// it automatically.
fn synthesize_egw_arena(stem: &str, egw_bytes: &[u8]) -> String {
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

fn extract_egw_display_title(egw_bytes: &[u8]) -> Option<String> {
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

fn split_console_commands(text: &str) -> Vec<String> {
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

fn register_server_cvars(
    cvars: &mut CvarRegistry,
    config: &ServerConfig,
    effective_etgold_msg: &str,
) {
    let _ = cvars.register(
        "sv_hostname",
        &config.hostname,
        CvarFlags::SERVERINFO | CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_maxclients",
        &config.max_clients.to_string(),
        CvarFlags::SERVERINFO | CvarFlags::LATCH,
    );
    let _ = cvars.register(
        "sv_maxClientsPerIp",
        &config.sv_max_clients_per_ip.to_string(),
        CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_privateClients",
        &config.sv_private_clients.to_string(),
        CvarFlags::SERVERINFO,
    );
    let _ = cvars.register(
        "sv_privatePassword",
        &config.sv_private_password,
        CvarFlags::empty(),
    );
    let _ = cvars.register("g_password", &config.g_password, CvarFlags::empty());
    let _ = cvars.register(
        "g_needpass",
        if config.g_password.is_empty() {
            "0"
        } else {
            "1"
        },
        CvarFlags::SERVERINFO,
    );
    let _ = cvars.register(
        "g_gametype",
        &config.gametype.to_string(),
        CvarFlags::SERVERINFO | CvarFlags::LATCH,
    );
    let _ = cvars.register("sv_fps", &config.sv_fps.to_string(), CvarFlags::SYSTEMINFO);
    let _ = cvars.register(
        "sv_pure",
        if config.sv_pure { "1" } else { "0" },
        CvarFlags::SYSTEMINFO | CvarFlags::SERVERINFO,
    );
    let _ = cvars.register(
        "sv_allowDownload",
        if config.sv_allow_download { "1" } else { "0" },
        CvarFlags::SERVERINFO | CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_wwwDownload",
        if config.sv_www_download { "1" } else { "0" },
        CvarFlags::ARCHIVE,
    );
    let _ = cvars.register("sv_wwwBaseURL", &config.sv_www_base_url, CvarFlags::ARCHIVE);
    let _ = cvars.register(
        "sv_wwwDlDisconnected",
        if config.sv_www_dl_disconnected {
            "1"
        } else {
            "0"
        },
        CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_wwwFallbackURL",
        &config.sv_www_fallback_url,
        CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_maxRate",
        &config.sv_max_rate.to_string(),
        CvarFlags::SERVERINFO | CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_minPing",
        &config.sv_min_ping.to_string(),
        CvarFlags::SERVERINFO | CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_maxPing",
        &config.sv_max_ping.to_string(),
        CvarFlags::SERVERINFO | CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_allowAnonymous",
        if config.sv_allow_anonymous { "1" } else { "0" },
        CvarFlags::SERVERINFO,
    );
    let _ = cvars.register(
        "sv_timeout",
        &config.client_timeout.as_secs().to_string(),
        CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_zombietime",
        &config.zombie_timeout.as_secs().to_string(),
        CvarFlags::ARCHIVE,
    );
    let _ = cvars.register("rconPassword", &config.rcon_password, CvarFlags::empty());
    let _ = cvars.register(
        "fs_game",
        &config.fs_game,
        CvarFlags::SYSTEMINFO | CvarFlags::INIT,
    );
    let _ = cvars.register("mapname", "", CvarFlags::SERVERINFO | CvarFlags::ROM);
    let _ = cvars.register("sv_serverid", "1", CvarFlags::SYSTEMINFO | CvarFlags::ROM);
    let _ = cvars.register("sv_cheats", "0", CvarFlags::SYSTEMINFO | CvarFlags::ROM);
    let _ = cvars.register(
        "version",
        &server_version_string(),
        CvarFlags::SERVERINFO | CvarFlags::ROM,
    );
    let _ = cvars.register(
        "protocol",
        &PROTOCOL_VERSION.to_string(),
        CvarFlags::SERVERINFO | CvarFlags::ROM,
    );
    let _ = cvars.register("dedicated", &config.dedicated.to_string(), CvarFlags::INIT);
    let _ = cvars.register(
        "gamename",
        &config.fs_game,
        CvarFlags::SERVERINFO | CvarFlags::ROM,
    );
    let _ = cvars.register(
        "sv_etgoldRequiredMessage",
        effective_etgold_msg,
        CvarFlags::ARCHIVE,
    );
    let master_slots = config.effective_master_slots();
    for (idx, slot) in master_slots.iter().enumerate() {
        let name = format!("sv_master{}", idx + 1);
        let val = slot.as_deref().unwrap_or("");
        let _ = cvars.register(&name, val, CvarFlags::ARCHIVE);
    }
    // ET:Legacy `vm_ext.h` extension discovery sentinel (#68).
    let _ = cvars.register(
        "//trap_GetValue",
        &game_import::TRAP_GETVALUE.to_string(),
        CvarFlags::ROM | CvarFlags::NOTABCOMPLETE,
    );
}

fn extract_raw_entity_lump(raw_bytes: &[u8], bsp: &BspMap) -> String {
    let entry = bsp.header.lumps[0];
    if let (Ok(off), Ok(len)) = (usize::try_from(entry.offset), usize::try_from(entry.length))
        && let Some(end) = off.checked_add(len)
        && end <= raw_bytes.len()
    {
        return etgold_vfs::decode_et_text(&raw_bytes[off..end]).into_owned();
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use etgold_net::{
        ClientEvent, ConnectionState, ETGOLD_USERINFO_KEY, EntityState, MAX_RELIABLE_COMMANDS,
        NetClient, NetClientConfig, OobPacket, PlayerState, ServerPrint, build_connect_packet,
        build_getchallenge, build_getinfo, build_rcon, client_etgold_userinfo,
        parse_challenge_response, parse_info_response, parse_oob_packet,
    };

    use super::*;
    use crate::challenge::CHALLENGE_MIN_INTERVAL;
    use crate::config::DEFAULT_ETGOLD_REQUIRED_MESSAGE;

    fn test_server_config() -> ServerConfig {
        ServerConfig {
            bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            hostname: "ETGold Loopback Test".to_owned(),
            sv_pure: false,
            rcon_password: "testpassword".to_owned(),
            ..ServerConfig::default()
        }
    }

    #[test]
    fn classic_server_accepts_etgold_and_legacy_clients_end_to_end() {
        let mut server = DedicatedServer::bind(test_server_config()).expect("bind server");
        let desc = MapDescriptor::classic("test_oasis");
        server
            .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
            .expect("load map");
        assert_eq!(server.mode(), EtGoldServerMode::Classic);

        let mut client_cfg = NetClientConfig::default();
        client_cfg.userinfo.set("name", "TestSoldier").unwrap();
        let mut client = NetClient::bind_ephemeral(client_cfg).expect("client");
        client.connect(server.local_addr()).expect("connect");

        let mut got_gamestate = false;
        let mut got_snapshot = false;
        let mut now = Instant::now();

        for step in 0..40 {
            now += Duration::from_millis(50);
            server.tick(50, now).expect("server tick");
            for ev in client.poll().expect("client poll") {
                match ev {
                    ClientEvent::Gamestate(gs) => {
                        assert_eq!(gs.map_name().as_deref(), Some("test_oasis"));
                        got_gamestate = true;
                    }
                    ClientEvent::Snapshot(snap) => {
                        assert!(snap.valid);
                        got_snapshot = true;
                    }
                    _ => {}
                }
            }
            if client.state() >= ConnectionState::Primed {
                let cmd = UserCmd {
                    server_time: (step + 1) * 50,
                    forward_move: 127,
                    ..Default::default()
                };
                client.push_usercmd(cmd);
                let _ = client.send_packet(false);
            }
            if got_gamestate && got_snapshot {
                break;
            }
        }

        assert!(got_gamestate, "client should receive svc_gamestate");
        assert!(got_snapshot, "client should receive live svc_snapshot");
        assert_eq!(server.active_client_count(), 1);
    }

    #[test]
    fn native_server_rejects_legacy_client_with_err_dialog_and_accepts_etgold() {
        let mut cfg = test_server_config();
        cfg.max_clients = 128;
        let mut server = DedicatedServer::bind(cfg).expect("bind server");
        let native_desc = MapDescriptor::native_world("tank_arena");
        server
            .load_map_with_world(&native_desc, Box::new(IbspCollisionWorld::empty()))
            .expect("load native map");
        assert_eq!(server.mode(), EtGoldServerMode::Native);

        let raw_client = UdpTransport::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            UdpTransportConfig::default(),
        )
        .expect("bind raw client");
        let server_addr = server.local_addr();
        let now = Instant::now();

        // 1. `getinfo` still advertises `protocol 84` alongside `etgold_mode = native`.
        raw_client
            .send_to(&build_getinfo(Some("abc")), server_addr)
            .unwrap();
        server.tick(50, now).unwrap();
        let mut buf = [0u8; 4096];
        let (len, _) = raw_client
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("infoResponse");
        let info = parse_info_response(&buf[..len], server_addr, 1).unwrap();
        assert_eq!(info.info.get("protocol"), Some("84"));
        assert_eq!(info.info.get("gamename"), Some("et"));
        assert_eq!(info.etgold_mode, Some(EtGoldServerMode::Native));

        // 2. Get challenge.
        raw_client
            .send_to(&build_getchallenge(), server_addr)
            .unwrap();
        server.tick(50, now).unwrap();
        let (len, _) = raw_client
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("challengeResponse");
        let challenge = parse_challenge_response(&buf[..len]).unwrap().challenge;

        // 3. Connect WITHOUT `etgold` key (simulating ET 2.60b / ET:Legacy).
        let mut legacy_info = InfoString::new();
        legacy_info.set("protocol", "84").unwrap();
        legacy_info.set("qport", "12345").unwrap();
        legacy_info
            .set("challenge", &challenge.to_string())
            .unwrap();
        legacy_info.set("name", "LegacyPlayer").unwrap();
        let connect_pkt = build_connect_packet(&legacy_info).unwrap();
        raw_client.send_to(&connect_pkt, server_addr).unwrap();
        server.tick(50, now).unwrap();

        let (len, _) = raw_client
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("[err_dialog] reply");
        let oob = parse_oob_packet(&buf[..len], server_addr, 0).unwrap();
        match oob {
            OobPacket::Print(body) => {
                assert!(
                    body.starts_with("[err_dialog]"),
                    "expected [err_dialog], got: {body}"
                );
                assert!(!body.contains("[err_update]"));
                assert!(!body.contains("[err_prot]"));
                let classified = ServerPrint::classify(&body);
                assert_eq!(
                    classified,
                    ServerPrint::Dialog(format!("{DEFAULT_ETGOLD_REQUIRED_MESSAGE}\n"))
                );
                assert_eq!(classified.user_message(), DEFAULT_ETGOLD_REQUIRED_MESSAGE);
            }
            other => panic!("expected OobPacket::Print, got {other:?}"),
        }
        assert_eq!(server.active_client_count(), 0);

        // 4. Replaying the consumed challenge must be rejected (#66).
        let mut etgold_info = legacy_info;
        etgold_info
            .set(ETGOLD_USERINFO_KEY, &client_etgold_userinfo())
            .unwrap();
        let replay_connect = build_connect_packet(&etgold_info).unwrap();
        raw_client.send_to(&replay_connect, server_addr).unwrap();
        server.tick(50, now).unwrap();
        let (len, _) = raw_client
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("replay rejection");
        let replay_oob = parse_oob_packet(&buf[..len], server_addr, 0).unwrap();
        assert!(matches!(
            replay_oob,
            OobPacket::Print(ref s) if s.contains("challenge")
        ));
        assert_eq!(server.active_client_count(), 0);

        // 5. Request a fresh challenge and connect WITH `etgold` key -> accepted (`connectResponse`).
        let t_fresh = now + CHALLENGE_MIN_INTERVAL;
        raw_client
            .send_to(&build_getchallenge(), server_addr)
            .unwrap();
        server.tick(50, t_fresh).unwrap();
        let (len, _) = raw_client
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("fresh challengeResponse");
        let fresh_challenge = parse_challenge_response(&buf[..len]).unwrap().challenge;
        assert_ne!(fresh_challenge, challenge);
        etgold_info
            .set("challenge", &fresh_challenge.to_string())
            .unwrap();
        let etgold_connect = build_connect_packet(&etgold_info).unwrap();
        raw_client.send_to(&etgold_connect, server_addr).unwrap();
        server.tick(50, t_fresh).unwrap();

        let (len, _) = raw_client
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("connectResponse");
        let oob = parse_oob_packet(&buf[..len], server_addr, 0).unwrap();
        assert_eq!(oob, OobPacket::ConnectResponse);
        assert_eq!(server.active_client_count(), 1);
    }

    #[test]
    fn classic_to_native_map_change_disconnects_legacy_clients_only() {
        let mut server = DedicatedServer::bind(test_server_config()).expect("bind");
        let classic = MapDescriptor::classic("oasis");
        server
            .load_map_with_world(&classic, Box::new(IbspCollisionWorld::empty()))
            .unwrap();

        // Connect a legacy client (no `etgold` key) and an ETGold client.
        let mut legacy_cfg = NetClientConfig::default();
        legacy_cfg.userinfo.remove(ETGOLD_USERINFO_KEY);
        legacy_cfg.userinfo.set("name", "LegacyUser").unwrap();
        let mut legacy = NetClient::bind_ephemeral(legacy_cfg).unwrap();
        legacy.connect(server.local_addr()).unwrap();

        let mut etgold_cfg = NetClientConfig::default();
        etgold_cfg
            .userinfo
            .set(ETGOLD_USERINFO_KEY, &client_etgold_userinfo())
            .unwrap();
        etgold_cfg.userinfo.set("name", "EtGoldUser").unwrap();
        let mut etgold = NetClient::bind_ephemeral(etgold_cfg).unwrap();
        etgold.connect(server.local_addr()).unwrap();

        let mut now = Instant::now();
        for _ in 0..25 {
            now += Duration::from_millis(50);
            server.tick(50, now).unwrap();
            let _ = legacy.poll();
            let _ = etgold.poll();
            if legacy.state() >= ConnectionState::Primed
                && etgold.state() >= ConnectionState::Primed
            {
                break;
            }
        }
        assert_eq!(server.active_client_count(), 2);

        // Transition to a Native map: legacy client must receive `disconnect "<message>"`.
        let native = MapDescriptor::native_world("tank_arena");
        server
            .load_map_with_world(&native, Box::new(IbspCollisionWorld::empty()))
            .unwrap();
        assert_eq!(server.mode(), EtGoldServerMode::Native);
        assert_eq!(server.active_client_count(), 1);

        let mut legacy_disconnect_reason = None;
        for _ in 0..10 {
            for ev in legacy.poll().unwrap() {
                if let ClientEvent::Disconnected(reason) = ev {
                    legacy_disconnect_reason = reason;
                }
            }
            if legacy_disconnect_reason.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            legacy_disconnect_reason.as_deref(),
            Some(DEFAULT_ETGOLD_REQUIRED_MESSAGE)
        );
        assert_ne!(etgold.state(), ConnectionState::Disconnected);
    }

    #[test]
    fn rcon_status_and_startup_warnings_work_and_malformed_udp_never_panics() {
        let mut cfg = test_server_config();
        cfg.etgold_required_message_override = Some("bad \u{2014} em-dash".to_owned());
        cfg.map_rotation = vec![
            MapDescriptor::classic("oasis"),
            MapDescriptor::native_world("tank_arena"),
        ];
        let mut server = DedicatedServer::bind(cfg).expect("bind");
        assert_eq!(
            server.etgold_required_message(),
            DEFAULT_ETGOLD_REQUIRED_MESSAGE
        );
        assert_eq!(server.startup_warnings().len(), 2);

        let sock = UdpTransport::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            UdpTransportConfig::default(),
        )
        .unwrap();
        let now = Instant::now();

        // Hostile/garbage packets must never panic.
        for junk in [
            &[][..],
            &[0xFF][..],
            &[0xFF, 0xFF, 0xFF, 0xFF][..],
            b"\xff\xff\xff\xffconnect \x00\xff\xff",
            &[0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07],
        ] {
            if !junk.is_empty() {
                let _ = sock.send_to(junk, server.local_addr());
            }
        }
        server.tick(50, now).unwrap();

        // Drain any rejection packets generated by malformed connect junk before testing RCON.
        let mut buf = [0u8; 4096];
        while sock.try_recv_from(&mut buf).unwrap().is_some() {}

        // Valid RCON command returns status text.
        sock.send_to(&build_rcon("testpassword", "status"), server.local_addr())
            .unwrap();
        server.tick(50, now + Duration::from_secs(1)).unwrap();
        let (len, _) = sock
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("rcon reply");
        let oob = parse_oob_packet(&buf[..len], server.local_addr(), 0).unwrap();
        match oob {
            OobPacket::Print(text) => assert!(text.contains("map: empty")),
            other => panic!("expected OobPacket::Print, got {other:?}"),
        }
    }

    #[test]
    fn egw_maps_appear_in_qagame_file_list_and_arena_probes_for_map_vote() {
        let root =
            std::env::temp_dir().join(format!("etgold-server-egw-mapvote-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let etmain = root.join("etmain");
        let maps_dir = etmain.join("maps");
        fs::create_dir_all(&maps_dir).unwrap();
        fs::write(maps_dir.join("oasis.bsp"), b"IBSP").unwrap();
        let egw_manifest = "version = 1\nname = \"tank_arena\"\nentity_string = \"{\\n\\\"classname\\\" \\\"worldspawn\\\"\\n\\\"message\\\" \\\"Tank Arena\\\"\\n}\"\n";
        fs::write(maps_dir.join("tank_arena.egw"), egw_manifest).unwrap();

        let mut cfg = test_server_config();
        cfg.fs_basepath = root.clone();
        cfg.fs_homepath = root.clone();
        let mut server = DedicatedServer::bind(cfg).expect("bind");

        // `G_FS_GETFILELIST("maps", ".bsp")` returns relative filenames including virtual `.bsp`
        // alias for `.egw` maps so stock `qagame` map vote sees `tank_arena`.
        let bsp_list = server.state.fs_get_file_list("maps", ".bsp");
        assert!(bsp_list.contains(&"oasis.bsp".to_owned()));
        assert!(bsp_list.contains(&"tank_arena.bsp".to_owned()));
        assert!(!bsp_list.iter().any(|p| p.contains('/')));

        // `G_FS_GETFILELIST("scripts", ".arena")` returns relative filenames including
        // `tank_arena.arena`, and `G_FS_FOPEN_FILE` yields a valid `.arena` definition.
        let arena_list = server.state.fs_get_file_list("scripts", ".arena");
        assert!(arena_list.contains(&"tank_arena.arena".to_owned()));
        assert!(!arena_list.iter().any(|p| p.contains('/')));

        let (arena_handle, arena_len) = server
            .state
            .fs_open_read("scripts/tank_arena.arena")
            .expect("tank_arena.arena should open");
        assert!(arena_len > 0);
        let arena_bytes = server.state.fs_read(arena_handle, arena_len as usize);
        server.state.fs_close(arena_handle);
        let arena_text = String::from_utf8(arena_bytes).unwrap();
        assert!(arena_text.contains("\"tank_arena\""));
        assert!(arena_text.contains("\"Tank Arena\""));
        assert!(arena_text.contains("wolfmp"));

        // `G_FS_FOPEN_FILE("maps/tank_arena.bsp", FS_READ)` resolves to `maps/tank_arena.egw` so
        // `qagame` accepts `callvote map tank_arena` and `GT_WOLF_MAPVOTE` entries.
        let (bsp_handle, bsp_len) = server
            .state
            .fs_open_read("maps/tank_arena.bsp")
            .expect("maps/tank_arena.bsp probe should succeed");
        assert!(bsp_len > 0);
        server.state.fs_close(bsp_handle);

        let _ = fs::remove_dir_all(&root);
    }

    struct MockVisibilityHost {
        entries: Vec<SnapshotEntityEntry>,
        view_client_num: i32,
        score: i16,
        callback_deny_ent: i32,
    }

    impl GameHost for MockVisibilityHost {
        fn init(
            &mut self,
            _level_time: i32,
            _random_seed: i32,
            _restart: bool,
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<(), ServerError> {
            Ok(())
        }
        fn shutdown(&mut self, _restart: bool, _engine: &mut dyn GameEngineBridge) {}
        fn client_connect(
            &mut self,
            _client_num: i32,
            _first_time: bool,
            _is_bot: bool,
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<Option<String>, ServerError> {
            Ok(None)
        }
        fn client_begin(
            &mut self,
            _client_num: i32,
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<(), ServerError> {
            Ok(())
        }
        fn client_userinfo_changed(
            &mut self,
            _client_num: i32,
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<(), ServerError> {
            Ok(())
        }
        fn client_disconnect(
            &mut self,
            _client_num: i32,
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<(), ServerError> {
            Ok(())
        }
        fn client_command(
            &mut self,
            _client_num: i32,
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<(), ServerError> {
            Ok(())
        }
        fn client_think(
            &mut self,
            _client_num: i32,
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<(), ServerError> {
            Ok(())
        }
        fn run_frame(
            &mut self,
            _level_time: i32,
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<(), ServerError> {
            Ok(())
        }
        fn console_command(
            &mut self,
            engine: &mut dyn GameEngineBridge,
        ) -> Result<bool, ServerError> {
            if engine.argv(0).eq_ignore_ascii_case("gprint_test") {
                engine.print("captured from qagame\n");
                return Ok(true);
            }
            Ok(false)
        }
        fn client_player_state(&self, _client_num: i32) -> PlayerState {
            let mut ps = PlayerState {
                client_num: self.view_client_num,
                ..PlayerState::default()
            };
            ps.persistant[0] = self.score;
            ps
        }
        fn snapshot_entities(&self) -> Vec<EntityState> {
            self.entries.iter().map(|e| e.entity).collect()
        }
        fn snapshot_entities_with_meta(&self) -> Vec<SnapshotEntityEntry> {
            self.entries.clone()
        }
        fn snapshot_callback_ext(
            &mut self,
            entity_num: i32,
            _view_client_num: i32,
            _real_client_num: i32,
            _engine: &mut dyn GameEngineBridge,
        ) -> bool {
            entity_num != self.callback_deny_ent
        }
    }

    fn make_meta_entry(
        number: i32,
        sv_flags: i32,
        single_client: i32,
        client_mask: u64,
        snapshot_callback: bool,
    ) -> SnapshotEntityEntry {
        SnapshotEntityEntry {
            entity: EntityState {
                number,
                ..EntityState::default()
            },
            sv_flags,
            single_client,
            client_mask,
            absmin: Vec3::ZERO,
            absmax: Vec3::ZERO,
            snapshot_callback,
        }
    }

    #[test]
    fn snapshot_filters_svf_flags_callbacks_spectator_client_num_classic_cap_and_primed_flag() {
        let mut entries = vec![
            make_meta_entry(0, 0, 0, 0, false), // slot_idx, must be included when viewing client 5
            make_meta_entry(5, 0, 0, 0, false), // ps.client_num, must be excluded
            make_meta_entry(10, SVF_NOCLIENT, 0, 0, false),
            make_meta_entry(11, SVF_SINGLECLIENT, 5, 0, false),
            make_meta_entry(12, SVF_SINGLECLIENT, 3, 0, false),
            make_meta_entry(13, SVF_NOTSINGLECLIENT, 5, 0, false),
            make_meta_entry(14, SVF_NOTSINGLECLIENT, 3, 0, false),
            make_meta_entry(15, SVF_CLIENTMASK, 0, 1u64 << 5, false),
            make_meta_entry(16, SVF_CLIENTMASK, 0, 1u64 << 2, false),
            make_meta_entry(17, SVF_BROADCAST, 0, 0, true), // allowed by callback
            make_meta_entry(18, SVF_BROADCAST, 0, 0, true), // denied by callback
        ];
        // Add extra entities to verify Classic MAX_SNAPSHOT_ENTITIES = 256 cap.
        for ent_num in 100..400 {
            entries.push(make_meta_entry(ent_num, SVF_BROADCAST, 0, 0, false));
        }

        let host = MockVisibilityHost {
            entries,
            view_client_num: 5,
            score: 42,
            callback_deny_ent: 18,
        };
        let mut server =
            DedicatedServer::bind_with_game(test_server_config(), Box::new(host)).expect("bind");
        let desc = MapDescriptor::classic("oasis");
        server
            .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
            .expect("load map");

        // Baselines must be populated after map-load settle frames (#64).
        assert!(server.state.world.baseline(11).is_some());
        assert!(server.state.world.baseline(17).is_some());

        let now = Instant::now();
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 34567);
        let mut uinfo = InfoString::new();
        uinfo.set("name", "SpecPlayer").unwrap();
        uinfo.set("etVersion", "ET Legacy v2.83").unwrap();
        let mut client = ServerClient::new_connected(0, addr, 1111, 999, uinfo, now);
        client.state = ClientSlotState::Primed;
        client.pure_verified = true;
        server.state.clients[0] = Some(client);

        server.send_client_messages(now);

        let slot = server.state.clients[0].as_ref().expect("slot 0");
        assert_eq!(slot.score, 42, "score must sync from PERS_SCORE");
        let snap = slot
            .snapshot_ring
            .iter()
            .flatten()
            .next()
            .expect("Primed client must receive initial snapshot");
        assert_ne!(
            snap.snap_flags & SNAPFLAG_NOT_ACTIVE,
            0,
            "Primed snapshot must carry SNAPFLAG_NOT_ACTIVE"
        );
        assert_eq!(
            snap.entities.len(),
            MAX_SNAPSHOT_ENTITIES,
            "Classic profile must cap snapshots at 256 entities"
        );
        let nums: Vec<i32> = snap.entities.iter().map(|e| e.number).collect();
        assert!(nums.contains(&0));
        assert!(!nums.contains(&5));
        assert!(!nums.contains(&10));
        assert!(nums.contains(&11));
        assert!(!nums.contains(&12));
        assert!(!nums.contains(&13));
        assert!(nums.contains(&14));
        assert!(nums.contains(&15));
        assert!(!nums.contains(&16));
        assert!(nums.contains(&17));
        assert!(!nums.contains(&18));
    }

    #[test]
    fn wwwdl_commands_and_protocol_hardening_work() {
        let root =
            std::env::temp_dir().join(format!("etgold-server-wwwdl-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let pk3_path = root.join("etmain/custom.pk3");
        fs::create_dir_all(pk3_path.parent().unwrap()).unwrap();
        fs::write(&pk3_path, vec![0x5Au8; 2048]).unwrap();

        let mut cfg = test_server_config();
        cfg.sv_allow_download = true;
        cfg.sv_www_download = true;
        cfg.sv_www_base_url = "https://dl.example.com".to_owned();
        cfg.sv_max_clients_per_ip = 1;
        let mut server = DedicatedServer::bind(cfg).expect("bind");
        let desc = MapDescriptor::classic("oasis");
        server
            .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
            .unwrap();
        let pak = etgold_vfs::PakInfo {
            name: "custom".to_owned(),
            game_dir: "etmain".to_owned(),
            path: pk3_path,
            checksum: 123,
            pure_checksum: 456,
            entry_count: 1,
        };
        server.state.pure_manifest = PureManifest::from_paks(77, vec![pak.clone()], vec![pak]);

        let now = Instant::now();
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40001);
        let mut uinfo = InfoString::new();
        uinfo.set("name", "Downloader").unwrap();
        uinfo.set("cl_wwwDownload", "1").unwrap();
        let mut client = ServerClient::new_connected(0, addr, 2222, 1234, uinfo, now);
        client.state = ClientSlotState::Primed;
        server.state.clients[0] = Some(client);

        server.execute_client_command(0, "download etmain/custom.pk3", false, now);
        assert!(server.state.clients[0].as_ref().unwrap().download.is_some());
        server.execute_client_command(0, "wwwdl ack", false, now);
        assert!(server.state.clients[0].as_ref().unwrap().download.is_some());
        server.execute_client_command(0, "wwwdl done", false, now);
        assert!(server.state.clients[0].as_ref().unwrap().download.is_none());

        // `wwwdl bbl8r` drops client cleanly into Zombie state.
        server.execute_client_command(0, "download etmain/custom.pk3", false, now);
        server.execute_client_command(0, "wwwdl bbl8r", false, now);
        assert_eq!(
            server.state.clients[0].as_ref().unwrap().state,
            ClientSlotState::Zombie
        );
        // Dropping an already-Zombie slot is idempotent.
        assert!(!server.drop_client_slot(0, "again", now));

        // Reliable queue overflow queues a pending drop instead of discarding the error (#66).
        let mut overflow_client =
            ServerClient::new_connected(1, addr, 2223, 1235, InfoString::new(), now);
        overflow_client.state = ClientSlotState::Active;
        server.state.clients[1] = Some(overflow_client);
        for i in 0..MAX_RELIABLE_COMMANDS {
            server
                .state
                .send_server_command(1, &format!("print \"msg {i}\""));
        }
        assert!(
            server
                .state
                .pending_drops
                .iter()
                .any(|(slot, reason)| *slot == 1 && reason.contains("overflow"))
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn console_chaining_vstr_cap_cvar_flags_serverinfo_sync_and_rcon_chunking() {
        let host = MockVisibilityHost {
            entries: Vec::new(),
            view_client_num: 0,
            score: 0,
            callback_deny_ent: -1,
        };
        let mut cfg = test_server_config();
        cfg.set_initial_cvar("custom_mod_cvar", "hello", CvarFlags::SERVERINFO.bits());
        let mut server = DedicatedServer::bind_with_game(cfg, Box::new(host)).expect("bind");
        let desc = MapDescriptor::classic("oasis");
        server
            .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
            .unwrap();
        let now = Instant::now();

        // Initial CLI cvar landed in CvarRegistry and CS_SERVERINFO (#67).
        assert_eq!(server.cvars().get_str("custom_mod_cvar"), Some("hello"));
        assert_eq!(
            server.state.build_serverinfo().get("custom_mod_cvar"),
            Some("hello")
        );

        // `;`-chained commands execute in order and `vstr` recursion aborts cleanly (#67).
        let chained = server.execute_console_command("set a \"vstr a\"; vstr a", now);
        assert!(chained.contains("vstr recursion limit exceeded"));

        // `ROM` cvars cannot be overwritten via console `set` or `G_CVAR_SET`; `LATCH` latches.
        let rom_out = server.execute_console_command("set mapname hacked", now);
        assert!(rom_out.contains("read-only"));
        assert_eq!(server.cvars().get_str("mapname"), Some("oasis"));
        let latch_out = server.execute_console_command("set sv_maxclients 16", now);
        assert!(latch_out.contains("restarting"));

        // `G_CVAR_REGISTER` preserves canonical uppercase `P` and updates `CS_SERVERINFO` (#67).
        let _ = server
            .state
            .cvar_register("P", "1210", CvarFlags::SERVERINFO.bits());
        assert_eq!(server.state.build_serverinfo().get("P"), Some("1210"));
        assert!(server.state.get_serverinfo().contains("\\P\\1210"));

        // Inspection commands (`cvarlist`, `serverinfo`, `systeminfo`, `reset`, `kickall`).
        assert!(
            server
                .execute_console_command("cvarlist sv_", now)
                .contains("sv_hostname")
        );
        assert!(
            server
                .execute_console_command("serverinfo", now)
                .contains("sv_hostname")
        );
        assert!(
            server
                .execute_console_command("systeminfo", now)
                .contains("sv_serverid")
        );
        assert!(
            server
                .execute_console_command("set sv_hostname Renamed", now)
                .contains("Renamed")
        );
        let reset_out = server.execute_console_command("reset sv_hostname", now);
        assert!(reset_out.contains("ETGold Loopback Test"));
        assert!(
            server
                .execute_console_command("kickall", now)
                .contains("Kicked 0")
        );

        // RCON redirect captures `G_PRINT` output and chunks replies to `<= 1300` bytes (#67).
        server.state.rcon_redirect = Some(String::new());
        let _ = server.execute_console_command("gprint_test", now);
        let captured = server.state.rcon_redirect.take().unwrap_or_default();
        assert_eq!(captured, "captured from qagame\n");

        let huge_text = "player_row 0 100 50 VeryLongPlayerName 127.0.0.1:27960\n".repeat(80);
        let chunks = chunk_rcon_output(&huge_text, MAX_RCON_CHUNK_BYTES);
        assert!(chunks.len() > 1);
        for chunk in &chunks {
            let pkt = build_oob_print_reply(chunk);
            assert!(
                pkt.len() <= 1300,
                "RCON reply datagram exceeded 1300 bytes: {}",
                pkt.len()
            );
        }
        assert_eq!(chunks.concat(), huge_text);
    }

    fn build_test_pcm_wav(
        sample_rate: u32,
        channels: u16,
        bits: u16,
        data_bytes: usize,
    ) -> Vec<u8> {
        let byte_rate = sample_rate * u32::from(channels) * u32::from(bits / 8);
        let block_align = channels * (bits / 8);
        let riff_size = (36 + data_bytes) as u32;
        let mut out = Vec::with_capacity(44 + data_bytes);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&riff_size.to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes()); // PCM
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&sample_rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data_bytes as u32).to_le_bytes());
        out.resize(44 + data_bytes, 0);
        out
    }

    fn write_stored_pk3_file(path: &Path, entry_name: &str, data: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let crc = etgold_vfs::crc32_bytes(data);
        let name_bytes = entry_name.as_bytes();
        let mut out = Vec::new();
        // Local file header
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // stored
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(data);
        let cd_offset = out.len() as u32;
        // Central directory header
        out.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(name_bytes);
        let cd_size = (out.len() as u32) - cd_offset;
        // End of central directory
        out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        fs::write(path, out).unwrap();
    }

    #[test]
    fn trap_get_value_wav_sound_length_and_pk3_qagame_extraction() {
        let root =
            std::env::temp_dir().join(format!("etgold-server-p68-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let basepath = root.join("base");
        let homepath = root.join("home");
        fs::create_dir_all(homepath.join("etmain/sound/vo")).unwrap();

        // 1.5 seconds of 22050 Hz, 16-bit mono PCM = 66150 bytes.
        let wav = build_test_pcm_wav(22_050, 1, 16, 66_150);
        fs::write(homepath.join("etmain/sound/vo/alert.wav"), &wav).unwrap();
        fs::write(homepath.join("etmain/sound/vo/corrupt.wav"), b"RIFFbad").unwrap();

        let candidate = qagame_library_candidates()[0];
        let payload = b"FAKE_QAGAME_BINARY_BYTES";
        write_stored_pk3_file(&basepath.join("etmain/mp_bin.pk3"), candidate, payload);

        let mut cfg = test_server_config();
        cfg.fs_basepath = basepath;
        cfg.fs_homepath = homepath.clone();

        // `.pk3` extraction fallback extracts qagame into `fs_homepath/<fs_game>/<candidate>` (#68).
        let (extracted, inferred) =
            discover_qagame_library(&cfg, false).expect("extract qagame from pk3");
        assert!(inferred.is_none());
        assert_eq!(extracted, homepath.join("etmain").join(candidate));
        assert_eq!(fs::read(&extracted).unwrap(), payload);

        let mut server =
            DedicatedServer::bind_with_game(cfg, Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)))
                .expect("bind");

        // `"//trap_GetValue" = "700"` with `ROM | NOTABCOMPLETE` (#68).
        let trap_cv = server
            .cvars()
            .get("//trap_GetValue")
            .expect("//trap_GetValue registered");
        assert_eq!(trap_cv.value(), "700");
        assert!(trap_cv.flags().contains(CvarFlags::ROM));
        assert!(trap_cv.flags().contains(CvarFlags::NOTABCOMPLETE));

        // WAV duration lookup (`G_REGISTERSOUND` / `G_GET_SOUND_LENGTH`, #68).
        let h1 = server.state.register_sound("sound/vo/alert.wav", false);
        assert!(h1 > 0);
        assert_eq!(server.state.get_sound_length(h1), 1500);
        assert_eq!(server.state.register_sound("sound/vo/alert.wav", false), h1);
        let h_bad = server.state.register_sound("sound/vo/corrupt.wav", false);
        assert!(h_bad > 0);
        assert_eq!(server.state.get_sound_length(h_bad), 0);
        assert_eq!(server.state.get_sound_length(999), 0);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn browser_telemetry_passwords_private_slots_version_and_master_slots() {
        let mut cfg = test_server_config();
        cfg.max_clients = 2;
        cfg.sv_private_clients = 1;
        cfg.sv_private_password = "vip".to_owned();
        cfg.g_password = "join".to_owned();
        cfg.sv_min_ping = 10;
        cfg.sv_max_ping = 250;
        cfg.sv_allow_anonymous = true;
        cfg.dedicated = 1;
        cfg.set_master_slot(1, "127.0.0.1:27950");

        let mut server = DedicatedServer::bind(cfg).expect("bind");
        let desc = MapDescriptor {
            name: "oasis".to_owned(),
            is_egw_world: false,
            max_clients: 2,
            max_entities: CLASSIC_MAX_GENTITIES,
            gametype: 2,
            uses_vehicles: false,
        };
        server
            .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
            .unwrap();

        // Consistent OS/arch version across cvars, serverinfo, and infoResponse (#69).
        let expected_ver = server_version_string();
        assert!(expected_ver.contains(std::env::consts::OS));
        assert!(expected_ver.contains(std::env::consts::ARCH));
        assert_eq!(
            server.cvars().get_str("version"),
            Some(expected_ver.as_str())
        );
        assert_eq!(
            server.state.build_serverinfo().get("version"),
            Some(expected_ver.as_str())
        );
        let info = server.state.build_info_response_info(Some("chal"));
        assert_eq!(info.get("version"), Some(expected_ver.as_str()));
        assert_eq!(info.get("g_needpass"), Some("1"));
        assert_eq!(info.get("sv_privateClients"), Some("1"));
        assert_eq!(info.get("g_humanplayers"), Some("0"));
        assert_eq!(info.get("sv_minPing"), Some("10"));
        assert_eq!(info.get("sv_maxPing"), Some("250"));
        assert_eq!(info.get("sv_allowAnonymous"), Some("1"));

        // Master manager respects `dedicated = 1` and syncs live `sv_master1` changes (#69).
        let now = Instant::now();
        assert!(server.master_mut().poll_due(now).is_empty());
        let _ = server.execute_console_command("set sv_master2 127.0.0.1:27951", now);
        assert_eq!(server.master_mut().targets().len(), 2);

        let connect_helper =
            |srv: &mut DedicatedServer, qport: &str, pw: &str, ts: Instant| -> OobPacket {
                let sock = UdpTransport::bind(
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
                    UdpTransportConfig::default(),
                )
                .unwrap();
                let addr = srv.local_addr();
                sock.send_to(&build_getchallenge(), addr).unwrap();
                srv.tick(50, ts).unwrap();
                let mut buf = [0u8; 4096];
                let (len, _) = sock
                    .recv_with_timeout(&mut buf, Duration::from_secs(1))
                    .unwrap()
                    .expect("challengeResponse");
                let ch = parse_challenge_response(&buf[..len]).unwrap().challenge;
                let mut ui = InfoString::new();
                ui.set("protocol", "84").unwrap();
                ui.set("qport", qport).unwrap();
                ui.set("challenge", &ch.to_string()).unwrap();
                ui.set("name", "Player").unwrap();
                if !pw.is_empty() {
                    ui.set("password", pw).unwrap();
                }
                sock.send_to(&build_connect_packet(&ui).unwrap(), addr)
                    .unwrap();
                srv.tick(50, ts).unwrap();
                let (len, _) = sock
                    .recv_with_timeout(&mut buf, Duration::from_secs(1))
                    .unwrap()
                    .expect("connect reply");
                parse_oob_packet(&buf[..len], addr, 0).unwrap()
            };

        // Wrong password rejected (#69).
        let bad_pw = connect_helper(&mut server, "1001", "wrong", now);
        assert!(matches!(bad_pw, OobPacket::Print(ref s) if s.contains("Invalid password")));

        // 1st public client fills the single non-private slot.
        assert_eq!(
            connect_helper(&mut server, "1002", "join", now + Duration::from_millis(50)),
            OobPacket::ConnectResponse
        );
        // 2nd public client sees "Server is full.\n" because 1 slot is reserved.
        let full = connect_helper(
            &mut server,
            "1003",
            "join",
            now + Duration::from_millis(100),
        );
        assert!(matches!(full, OobPacket::Print(ref s) if s.contains("Server is full")));
        // Client with `sv_privatePassword` claims the reserved private slot.
        assert_eq!(
            connect_helper(&mut server, "1004", "vip", now + Duration::from_millis(150)),
            OobPacket::ConnectResponse
        );
        assert_eq!(server.active_client_count(), 2);
    }
}
