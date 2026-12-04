//! Dedicated server engine (`DedicatedServer`): UDP loop, OOB & Netchan routing, Classic/Native
//! mode gating (#50), `sv_pure` verification, pk3 downloads, RCON, master heartbeats, and game
//! module hosting (#49).

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use etgold_bsp::{EgwHeightfieldTileData, EgwManifest, EgwNavMesh};
use etgold_cvar::{BigInfoString, CmdArgs, Cvar, CvarFlags, CvarRegistry, InfoString};
use etgold_net::{
    CS_SYSTEMINFO, ClientMessage, DownloadMessage, ETGOLD_CLIENT_VERSION, ETGOLD_PROFILE_KEY,
    EntityState, EtGoldCapabilities, EtGoldServerMode, InlineAreaMask, MAX_BATCH_SIZE, MAX_MSGLEN,
    MAX_PACKETLEN, MsgWriter, OOB_HEADER, PROTOCOL_VERSION, PlayerState, ProtocolProfile,
    SNAPFLAG_NOT_ACTIVE, SNAPFLAG_SERVERCOUNT, SV_ETGOLD_MAPS_KEY, SV_FOG_DIST_KEY,
    SV_MIN_VIEW_DIST_KEY, ServerOobRequest, Snapshot, UdpTransport, UdpTransportConfig, UserCmd,
    build_challenge_response, build_connect_response, build_oob_error_dialog,
    build_oob_print_reply, is_oob_packet, parse_client_message_into, parse_server_oob_packet,
    parse_userinfo_etgold, satisfies_etgold_min, set_etgold_server_info, short2angle,
};
use etgold_physics::{
    CollisionWorld, EgwCollisionWorld, EgwHeightfieldData, IbspCollisionWorld, LinkedEntity,
    PERS_TEAM, PmFlags, PmType, STAT_HEALTH, STAT_PLAYER_CLASS, TraceResult, VehicleDefRegistry,
};
use etgold_quicdl::{QuicDlServer, SYSTEMINFO_KEY as QUICDL_SYSTEMINFO_KEY};
use etgold_vfs::{Vfs, VfsConfig, normalize_vfs_dir, normalize_vfs_path};
use glam::Vec3;

use crate::anticheat::{
    AdminReviewState, DEFAULT_DEMO_BUFFER_MAX_BYTES, RollingDemoBuffer, SuspicionTracker,
};
use crate::bots::{
    BOT_STATUS_PING_MS, BotCommand, BotDebugConfig, BotFillMode, BotMatchPhase,
    BotPlayerObservation, BotRuntime, BotTeam, BotWorldContext, SensoryEvent, SensoryEventKind,
    SpawnedBotSlot, build_bot_userinfo, load_navmesh_from_vfs, parse_bot_command,
};
use crate::challenge::ChallengeTable;
use crate::client::{ClientSlotState, ServerClient};
use crate::config::{
    CLASSIC_MAX_CLIENTS, CLASSIC_MAX_GENTITIES, MapDescriptor, NATIVE_MAX_CLIENTS,
    NATIVE_MAX_GENTITIES, ServerConfig, check_mixed_map_rotation, normalize_server_fog_dist,
    normalize_server_view_dist, validate_etgold_required_message,
};
use crate::error::ServerError;
use crate::fingerprint::{
    DEFAULT_MAX_FINGERPRINT_RECORDS, DEFAULT_RETENTION_DAYS, FingerprintAction, FingerprintMatcher,
    FingerprintPersistWorker, FingerprintStore, HandshakeSignal, IdentityHints, NetworkSignal,
    PRIVACY_DISCLOSURE_NOTICE, PlayerFingerprint, SECS_PER_DAY, SharedBanEntry,
};
use crate::game_abi::{
    BuiltinClassicGameHost, GameEngineBridge, GameHost, NativeGameHost, SVF_BROADCAST,
    SVF_CLIENTMASK, SVF_NOCLIENT, SVF_NOTSINGLECLIENT, SVF_SINGLECLIENT, SnapshotEntityEntry,
    game_import, qagame_library_candidates,
};
use crate::interest::{
    AssembledSnapshotEntities, ClientInterestState, DEFAULT_CELL_SIZE, DEFAULT_MTU_PAYLOAD_LIMIT,
    DEFAULT_MTU_TRAILER_RESERVE, DynamicMtuBudget, EntityTeam, FAR_ENTITY_DISTANCE, InterestEngine,
    ObserverView, QuantizedSoundOrigin,
};
use crate::map_load_cache::{
    DiscoverableMapsCache, InfoBroadcastCoalescer, PreloadedMapPayload, load_map_payload_once,
};
use crate::master::{MasterManager, OobQueryLimiter, RconGuard, RconVerdict};
use crate::pure::{
    ClientDownload, DownloadRateLimiter, MAX_DOWNLOAD_WINDOW, PureManifest, PureVerifyResult,
    WwwdlAction,
};
use crate::quicdl::{QuicDlPlayer, ServerQuicDlPolicy};
use crate::territory::{
    DEFAULT_TERRITORY_SMOOTH_CONFIGSTRING_INTERVAL_MS, MAX_NATIVE_FIRETEAMS_PER_TEAM, MatchOutcome,
    NATIVE_FIRETEAM_NAMES_ALLIES, NATIVE_FIRETEAM_NAMES_AXIS, PlayerPresence, SpawnOptionKind,
    TerritoryClientSync, TerritoryConfig, TerritoryEngine, TerritoryEvent, TerritoryMode,
    TerritorySpawnChoice, WinReason,
};
use crate::timing::{CommandTimingVerdict, NATIVE_PMOVE_MSEC, NATIVE_SV_FPS};
use crate::vehicles::{
    LoadedVehicleDefs, NativeVehicleGameHost, PC_ENGINEER, parse_vehicle_spawns,
};
use crate::vote::CallVoteManager;
use crate::world::ServerWorld;
use crate::world_bounds::{
    BoundsPlayerObservation, WorldBoundsEvent, WorldBoundsPolicy, WorldBoundsTracker,
};

/// Upper bound on UDP datagrams processed per [`DedicatedServer::poll_network`] call so a flood
/// cannot starve simulation frames (scaled up dynamically with `max_clients`, #80).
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
/// Minimum interval between `/report` commands per client (#81).
const REPORT_MIN_INTERVAL: Duration = Duration::from_secs(10);
/// Minimum interval between retransmitting full `svc_gamestate` payloads on stale `server_id` (#66).
const GAMESTATE_RESEND_INTERVAL: Duration = Duration::from_secs(1);
/// Maximum spatial interest query radius in Native mode (Quake units, #71).
const DEFAULT_NATIVE_VIEW_DISTANCE: f32 = FAR_ENTITY_DISTANCE * 4.0;
/// Bounded channel capacity for non-blocking `FS_APPEND_SYNC` background file appends (#80).
const ASYNC_APPEND_CHANNEL_CAPACITY: usize = 4096;
/// Evidence clip capture window in milliseconds (30 seconds, #81).
const DEFAULT_EVIDENCE_CLIP_WINDOW_MS: i32 = 30_000;
/// Interval between periodic passive fingerprint evaluations per active client (#82).
const FINGERPRINT_EVAL_INTERVAL: Duration = Duration::from_secs(30);
/// Maximum number of active clients evaluated per tick by `periodic_fingerprint_maintenance` so
/// bursts never stall the simulation loop (#133).
const MAX_FINGERPRINT_EVALS_PER_TICK: usize = 2;
/// Interval between periodic expired-record purges on [`FingerprintStore`] (#82).
const FINGERPRINT_PURGE_INTERVAL: Duration = Duration::from_secs(300);
/// Default fingerprint ban duration in days when omitted from `fp_ban` (#82).
const DEFAULT_FP_BAN_DAYS: u64 = 30;
/// `CS_LEVEL_START_TIME` (`11`): server timestamp when the active round began.
const CS_LEVEL_START_TIME: u16 = 11;
/// `CS_INTERMISSION` (`12`): non-zero during end-of-round intermission.
const CS_INTERMISSION: u16 = 12;
/// `CS_MULTI_MAPWINNER` (`14`): winning team info string (`\w\0` = Axis, `\w\1` = Allies).
const CS_MULTI_MAPWINNER: u16 = 14;
/// `CS_WOLFINFO` (`21`): `\gamestate\N` (`0` playing, `3` intermission, `4` waiting for players).
const CS_WOLFINFO: u16 = 21;
/// `CS_INTERMISSION_START_TIME` (`36`): server timestamp when intermission started.
const CS_INTERMISSION_START_TIME: u16 = 36;
/// Automatic Territory intermission duration before restarting the round (60s, matches debriefing).
const TERRITORY_INTERMISSION_DURATION_MS: i32 = 60_000;
/// Short restart delay once every active human player clicks READY (or when the server is empty).
const TERRITORY_INTERMISSION_READY_DELAY_MS: i32 = 1_500;
/// `CS_FIRETEAMS` (`893`), classic slots `0..12`.
const CS_FIRETEAMS: u16 = 893;
/// Classic `MAX_FIRETEAMS` (`12`).
const MAX_CLASSIC_FIRETEAMS: u16 = 12;
/// `CS_FIRETEAMS_EXT` (`923`), Native extended fireteam slots `12..32`.
const CS_FIRETEAMS_EXT: u16 = 923;
/// Extended Native fireteam slot count (`20`).
const MAX_FIRETEAMS_EXT: u16 = 20;
/// Proximity radius (Quake units) for engineer forward-spawn construction and sabotage.
const FORWARD_SPAWN_WORK_RADIUS: f32 = 256.0;
/// Engineer pliers build rate (% per second) on forward spawns.
const FORWARD_SPAWN_BUILD_PCT_PER_SEC: f32 = 25.0;
/// Construction progress (%) applied per `construct_spawn` command step.
const FORWARD_SPAWN_COMMAND_STEP_PCT: f32 = 25.0;
/// Internal bridge channel key for receiving territory events from `NativeVehicleGameHost`.
const TERRITORY_HOST_EVENT_KEY: &str = "__etgold_territory_event";
/// Internal bridge query prefix for syncing per-client territory spawn/supply state.
const TERRITORY_CLIENT_SYNC_PREFIX: &str = "etgold_territory_client:";

/// Command dispatched to the background `FS_APPEND_SYNC` file-append worker thread (#80).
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
/// off the simulation tick thread, flushed cleanly on shutdown / [`Drop`] (#80).
struct AsyncAppendLogWriter {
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
    fn spawn() -> Option<Self> {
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

    fn open(&self, handle: i32, file: File) -> Result<(), File> {
        match self.tx.send(AsyncAppendCmd::Open { handle, file }) {
            Ok(()) => Ok(()),
            Err(mpsc::SendError(AsyncAppendCmd::Open { file, .. })) => Err(file),
            Err(_) => unreachable!("send error carries the original Open command"),
        }
    }

    fn try_write(&self, handle: i32, data: &[u8]) {
        if let Err(err) = self.tx.try_send(AsyncAppendCmd::Write {
            handle,
            data: data.to_vec(),
        }) {
            tracing::debug!(handle, %err, "dropped async FS_APPEND_SYNC chunk under disk pressure");
        }
    }

    fn close(&self, handle: i32) {
        let _ = self.tx.send(AsyncAppendCmd::Close { handle });
    }

    #[cfg(test)]
    fn flush_all(&self) {
        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        if self.tx.send(AsyncAppendCmd::FlushAll(ack_tx)).is_ok() {
            let _ = ack_rx.recv();
        }
    }

    fn shutdown(&mut self) {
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

/// Cached pre-formatted OOB `getinfo` / `getstatus` payload components, invalidated whenever
/// serverinfo or connected player score/ping/name state changes (#80).
#[derive(Debug, Default)]
struct OobReplyCache {
    dirty: bool,
    info_base: String,
    status_info: String,
    status_players: String,
}

/// Active file handle opened by the game module via `G_FS_FOPEN_FILE`.
#[derive(Debug)]
enum OpenGameFile {
    Read { data: Vec<u8>, cursor: usize },
    Write { file: File, sync: bool },
    AsyncAppendSync { bytes_written: u64 },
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
    /// `O(1)` lookup from `(client_addr, qport)` to client slot index (#80).
    client_index: HashMap<(SocketAddr, u16), usize>,
    /// Incremental count of `Connected | Primed | Active` client slots (#80).
    active_client_count: usize,
    /// Incremental count of live server-hosted bot slots (#156).
    active_bot_count: usize,
    /// Flat `entity_num`-indexed baseline table for zero-clone `write_snapshot_with_slice` (#78).
    flat_baselines: Vec<EntityState>,
    /// Cached formatted `getinfo`/`getstatus` OOB replies (#80).
    oob_cache: OobReplyCache,
    /// Lazily spawned background writer offloading `FS_APPEND_SYNC` disk appends (#80).
    async_log_writer: Option<AsyncAppendLogWriter>,
    /// Whether passive player fingerprinting & privacy notice are enabled
    /// (`sv_fingerprintEnabled`).
    fingerprint_enabled: bool,
    /// Whether high-confidence fingerprint matches auto-kick (`sv_fingerprintAutoKick`).
    fingerprint_auto_kick: bool,
    /// Set when `sv_demoRecord` or `sv_demoMaxMiB` changes so `DedicatedServer` syncs
    /// `demo_buffer`.
    demo_cvars_dirty: bool,
    /// Set when any `bot_*` cvar changes so `DedicatedServer` syncs `bot_runtime` (#156).
    bot_cvars_dirty: bool,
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
    discoverable_maps_cache: DiscoverableMapsCache,
    info_broadcast_coalescer: InfoBroadcastCoalescer,
    rcon_redirect: Option<String>,
    master_dirty: bool,
    fatal_game_error: Option<String>,
    territory_client_sync: HashMap<i32, TerritoryClientSync>,
    territory_client_sync_dirty: Vec<i32>,
    pending_territory_host_events: Vec<String>,
    /// `etgold_quicdl` systeminfo value while QuicDL runs on the game port.
    quicdl_offer: Option<String>,
    /// Data-driven vehicle definitions loaded from VFS for the active map (#168).
    vehicle_defs: LoadedVehicleDefs,
}

impl ServerState {
    const fn is_live_client_state(state: ClientSlotState) -> bool {
        matches!(
            state,
            ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active
        )
    }

    fn invalidate_oob_cache(&mut self) {
        self.oob_cache.dirty = true;
    }

    fn set_territory_client_sync(&mut self, cid: i32, sync: TerritoryClientSync) {
        if self.territory_client_sync.get(&cid) == Some(&sync) {
            return;
        }
        self.territory_client_sync.insert(cid, sync);
        if !self.territory_client_sync_dirty.contains(&cid) {
            self.territory_client_sync_dirty.push(cid);
        }
    }

    fn remove_territory_client_sync(&mut self, cid: i32) {
        self.territory_client_sync.remove(&cid);
        self.territory_client_sync_dirty.retain(|&id| id != cid);
    }

    fn clear_territory_client_syncs(&mut self) {
        self.territory_client_sync.clear();
        self.territory_client_sync_dirty.clear();
    }

    fn rebuild_flat_baselines(&mut self) {
        let baselines = self.world.baselines();
        let Some((&max_key, _)) = baselines.last_key_value() else {
            self.flat_baselines.clear();
            return;
        };
        let len = (usize::from(max_key) + 1).min(NATIVE_MAX_GENTITIES);
        self.flat_baselines.clear();
        self.flat_baselines.resize(len, EntityState::default());
        for (&num, &ent) in baselines {
            if let Some(slot) = self.flat_baselines.get_mut(usize::from(num)) {
                *slot = ent;
            }
        }
    }

    fn set_client_slot(&mut self, slot_idx: usize, client: ServerClient) {
        if let Some(prev) = self.clients[slot_idx].take()
            && Self::is_live_client_state(prev.state)
        {
            if !prev.is_bot
                && self.client_index.get(&(prev.addr, prev.netchan.qport)) == Some(&slot_idx)
            {
                self.client_index.remove(&(prev.addr, prev.netchan.qport));
            }
            self.active_client_count = self.active_client_count.saturating_sub(1);
            if prev.is_bot {
                self.active_bot_count = self.active_bot_count.saturating_sub(1);
            }
        }
        if Self::is_live_client_state(client.state) {
            if !client.is_bot {
                self.client_index
                    .insert((client.addr, client.netchan.qport), slot_idx);
            }
            self.active_client_count = self.active_client_count.saturating_add(1);
            if client.is_bot {
                self.active_bot_count = self.active_bot_count.saturating_add(1);
            }
        }
        self.clients[slot_idx] = Some(client);
        self.invalidate_oob_cache();
    }

    fn remove_client_slot(&mut self, slot_idx: usize) {
        if let Some(prev) = self.clients[slot_idx].take()
            && Self::is_live_client_state(prev.state)
        {
            if !prev.is_bot
                && self.client_index.get(&(prev.addr, prev.netchan.qport)) == Some(&slot_idx)
            {
                self.client_index.remove(&(prev.addr, prev.netchan.qport));
            }
            self.active_client_count = self.active_client_count.saturating_sub(1);
            if prev.is_bot {
                self.active_bot_count = self.active_bot_count.saturating_sub(1);
            }
            self.invalidate_oob_cache();
        }
    }

    fn mark_client_zombie_in_index(
        &mut self,
        slot_idx: usize,
        addr: SocketAddr,
        qport: u16,
        was_live: bool,
    ) {
        if self.client_index.get(&(addr, qport)) == Some(&slot_idx) {
            self.client_index.remove(&(addr, qport));
        }
        if was_live {
            self.active_client_count = self.active_client_count.saturating_sub(1);
            self.invalidate_oob_cache();
        }
    }

    fn lookup_client_slot(&self, addr: SocketAddr, qport: u16) -> Option<usize> {
        let &idx = self.client_index.get(&(addr, qport))?;
        self.clients
            .get(idx)
            .and_then(Option::as_ref)
            .is_some_and(|c| {
                c.addr == addr && c.netchan.qport == qport && Self::is_live_client_state(c.state)
            })
            .then_some(idx)
    }

    fn shutdown_async_log_writer(&mut self) {
        if let Some(mut writer) = self.async_log_writer.take() {
            writer.shutdown();
        }
    }

    fn refresh_oob_cache(&mut self) {
        if !self.oob_cache.dirty {
            return;
        }
        self.oob_cache.info_base = self.build_info_response_info(None).to_wire_string();
        self.oob_cache.status_info = self.build_serverinfo().to_wire_string();
        self.oob_cache.status_players.clear();
        for client in self.clients.iter().flatten() {
            if !Self::is_live_client_state(client.state) {
                continue;
            }
            let clean_name: String = client
                .name()
                .chars()
                .filter(|c| !matches!(c, '"' | '\r' | '\n' | '\0'))
                .collect();
            let _ = writeln!(
                self.oob_cache.status_players,
                "{} {} \"{}\"",
                client.score, client.ping_ms, clean_name
            );
        }
        self.oob_cache.dirty = false;
    }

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

    const fn active_client_count(&self) -> usize {
        self.active_client_count
    }

    const fn active_bot_count(&self) -> usize {
        self.active_bot_count
    }

    const fn human_client_count(&self) -> usize {
        self.active_client_count
            .saturating_sub(self.active_bot_count)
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
        if self.fingerprint_enabled && !info.contains_key("sv_privacyNotice") {
            let _ = info.set("sv_privacyNotice", PRIVACY_DISCLOSURE_NOTICE);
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
        if let Some(min_view) = self.config.effective_sv_min_view_dist() {
            let _ = info.set(SV_MIN_VIEW_DIST_KEY, &min_view.to_string());
        }
        if let Some(fog_dist) = self.config.effective_sv_fog_dist() {
            let _ = info.set(SV_FOG_DIST_KEY, &fog_dist.to_string());
        }
        if let Some(offer) = self.quicdl_offer.as_deref()
            && self.config.sv_quic_download
            && self.config.sv_allow_download
        {
            let _ = info.set(QUICDL_SYSTEMINFO_KEY, offer);
        }
        if self.config.advertise_etgold_info {
            let advertised = self.discoverable_maps_cache.get_or_refresh(&self.vfs);
            if !advertised.is_empty() {
                let _ = info.set(SV_ETGOLD_MAPS_KEY, &advertised);
            }
        }
        for cvar in self.cvars.iter() {
            if !cvar.flags().contains(CvarFlags::SYSTEMINFO) {
                continue;
            }
            if cvar.name().eq_ignore_ascii_case(SV_MIN_VIEW_DIST_KEY)
                || cvar.name().eq_ignore_ascii_case(SV_FOG_DIST_KEY)
            {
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
        self.invalidate_oob_cache();
    }

    fn sync_and_broadcast_info_configstrings(&mut self, flags: CvarFlags) {
        let to_sync = self.info_broadcast_coalescer.record_or_flush_now(flags);
        self.flush_info_configstrings(to_sync);
    }

    fn flush_info_configstrings(&mut self, flags: CvarFlags) {
        if flags.contains(CvarFlags::SERVERINFO) {
            let serverinfo = self.build_serverinfo().to_wire_string();
            self.set_configstring(0, &serverinfo);
            self.invalidate_oob_cache();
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
        self.invalidate_oob_cache();
        if name.eq_ignore_ascii_case("sv_quicDownload")
            || name.eq_ignore_ascii_case("sv_allowDownload")
        {
            self.sync_and_broadcast_info_configstrings(CvarFlags::SYSTEMINFO);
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
        } else if name.eq_ignore_ascii_case("sv_demoRecord")
            || name.eq_ignore_ascii_case("sv_demoMaxMiB")
        {
            self.demo_cvars_dirty = true;
        } else if name.eq_ignore_ascii_case("sv_fingerprintEnabled") {
            self.fingerprint_enabled = value.trim() != "0";
            self.sync_and_broadcast_info_configstrings(CvarFlags::SERVERINFO);
        } else if name.eq_ignore_ascii_case("sv_fingerprintAutoKick") {
            self.fingerprint_auto_kick = value.trim() != "0";
        } else if name.is_char_boundary(4) && name[..4].eq_ignore_ascii_case("bot_") {
            self.bot_cvars_dirty = true;
            if name.eq_ignore_ascii_case("bot_skill") {
                let _ = self.cvars.force_set("bot_difficulty", value);
            } else if name.eq_ignore_ascii_case("bot_difficulty") {
                let _ = self.cvars.force_set("bot_skill", value);
            }
        }
    }

    fn build_info_response_info(&self, challenge: Option<&str>) -> InfoString {
        let mut info = InfoString::new();
        if let Some(ch) = challenge {
            let _ = info.set("challenge", ch);
        }
        let active_clients = self.active_client_count();
        let human_clients = self.human_client_count();
        let bot_clients = self.active_bot_count();
        let _ = info.set("protocol", &PROTOCOL_VERSION.to_string());
        let _ = info.set("hostname", &self.config.hostname);
        let _ = info.set("mapname", &self.world.map_name);
        let _ = info.set("clients", &active_clients.to_string());
        let _ = info.set("g_humanplayers", &human_clients.to_string());
        let _ = info.set("bots", &bot_clients.to_string());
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

    fn cvar_modification_count(&self, handle: i32) -> Option<i32> {
        let idx = usize::try_from(handle.checked_sub(1)?).ok()?;
        let name = self.vm_cvar_handles.get(idx)?;
        let cv = self.cvars.get(name)?;
        Some(cv.modification_count() as i32)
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
                    && !client.is_bot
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
            && !client.is_bot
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
        fn send_cs(state: &mut ServerState, text: &str) {
            for (slot_idx, slot) in state.clients.iter_mut().enumerate() {
                if let Some(client) = slot.as_mut()
                    && !client.is_bot
                    && client.gamestate_sent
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
                    state.pending_drops.push((slot_idx, reason.to_owned()));
                }
            }
        }
        if self.world.set_configstring(index, value) {
            let escaped = value.replace('"', "");
            let cmd = format!("cs {index} \"{escaped}\"");
            // `MAX_STRING_CHARS` is 1024; split oversized runtime configstrings via canonical
            // `bcs0`/`bcs1`/`bcs2` commands matching `SV_SendConfigstring` and `ServerCommandFilter`.
            const MAX_CS_CMD_BYTES: usize = 1000;
            const MAX_BCS_CHUNK_BYTES: usize = 960;
            if cmd.len() < MAX_CS_CMD_BYTES {
                send_cs(self, &cmd);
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
                    send_cs(self, &format!("bcs0 {index} \"{}\"", chunks[0]));
                    send_cs(self, &format!("bcs2 {index} \"\""));
                } else {
                    for (i, chunk) in chunks.iter().enumerate() {
                        let op = if i == 0 {
                            "bcs0"
                        } else if i + 1 == chunks.len() {
                            "bcs2"
                        } else {
                            "bcs1"
                        };
                        send_cs(self, &format!("{op} {index} \"{chunk}\""));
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
        // Offload `FS_APPEND_SYNC` (e.g. `g_logSync 1` game logs) onto a bounded background writer
        // thread so disk flushes never stall the simulation tick thread (#80).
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
            OpenGameFile::AsyncAppendSync { .. } => -1,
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
            OpenGameFile::AsyncAppendSync { bytes_written } => {
                i32::try_from(*bytes_written).unwrap_or(-1)
            }
        }
    }

    fn fs_close(&mut self, handle: i32) {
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

    fn cvar_set_description(&mut self, name: &str, description: &str) {
        if name == TERRITORY_HOST_EVENT_KEY {
            self.pending_territory_host_events
                .push(description.to_owned());
        }
    }

    fn vm_ext_get_value(&self, key: &str) -> Option<String> {
        if let Some(cid_str) = key.strip_prefix(TERRITORY_CLIENT_SYNC_PREFIX) {
            return cid_str
                .parse::<i32>()
                .ok()
                .and_then(|cid| self.territory_client_sync.get(&cid))
                .map(|sync| sync.encode());
        }
        match key {
            "trap_GetValue" => Some(game_import::TRAP_GETVALUE.to_string()),
            "trap_DemoSupport_Game" => Some(game_import::G_DEMOSUPPORT.to_string()),
            "trap_SnapshotCallbackExt_Game" => {
                Some(game_import::G_SNAPSHOT_CALLBACK_EXT.to_string())
            }
            "trap_SnapshotSetClientMask_Game" => {
                Some(game_import::G_SNAPSHOT_SETCLIENTMASK.to_string())
            }
            "trap_Cvar_SetDescription_Game" => Some(game_import::G_CVAR_SETDESCRIPTION.to_string()),
            "engine_version" => Some(format!(
                "ET Legacy v2.83.2 ETGold/{}",
                env!("CARGO_PKG_VERSION")
            )),
            "trap_FS_Seek" => Some(game_import::TRAP_FS_SEEK.to_string()),
            "trap_FS_Tell" => Some(game_import::TRAP_FS_TELL.to_string()),
            _ => None,
        }
    }

    fn territory_client_sync(&self, client_num: i32) -> Option<TerritoryClientSync> {
        self.territory_client_sync.get(&client_num).copied()
    }

    fn take_dirty_territory_client_syncs(
        &mut self,
        out: &mut Vec<(i32, TerritoryClientSync)>,
    ) -> bool {
        out.clear();
        for cid in self.territory_client_sync_dirty.drain(..) {
            if let Some(&sync) = self.territory_client_sync.get(&cid) {
                out.push((cid, sync));
            }
        }
        true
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
    interest_engine: InterestEngine,
    callvote: CallVoteManager,
    territory_engine: Option<TerritoryEngine>,
    territory_manifest: Option<EgwManifest>,
    territory_last_input: HashMap<usize, (i32, [i32; 3])>,
    territory_selected_spawns: HashMap<usize, TerritorySpawnChoice>,
    territory_intermission: bool,
    territory_match_started: bool,
    territory_intermission_ready: BTreeSet<usize>,
    territory_players_scratch: Vec<PlayerPresence>,
    world_bounds: WorldBoundsTracker,
    world_bounds_players_scratch: Vec<BoundsPlayerObservation>,
    bot_runtime: BotRuntime,
    suspicion: SuspicionTracker,
    demo_buffer: RollingDemoBuffer,
    admin_review: AdminReviewState,
    fingerprints: FingerprintStore,
    fingerprint_matcher: FingerprintMatcher,
    fingerprint_store_path: Option<PathBuf>,
    fingerprint_persist_worker: Option<FingerprintPersistWorker>,
    fingerprint_eval_cursor: usize,
    last_fingerprint_purge_at: Instant,
    hosts: GameHostPair,
    game_initialized: bool,
    restart_time_ms: Option<i32>,
    last_restart_frame: Option<u64>,
    msg_writer: MsgWriter,
    tx_buf: Vec<u8>,
    tx_batch: Vec<(Vec<u8>, SocketAddr)>,
    tx_pool: Vec<Vec<u8>>,
    /// `sv_dlRate` budget shared by every UDP `.pk3` download.
    download_rate: DownloadRateLimiter,
    /// Client slot that gets the first download block next frame (round-robin fairness).
    download_cursor: usize,
    /// QUIC downloads for ETGold clients on the game port (`sv_quicDownload`).
    quicdl: Option<QuicDlServer>,
    quicdl_policy: Arc<ServerQuicDlPolicy>,
    /// Players last published to [`Self::quicdl_policy`].
    quicdl_players: Vec<QuicDlPlayer>,
    /// `server_id` whose pure manifest [`Self::quicdl_policy`] serves.
    quicdl_server_id: Option<i32>,
    rx_batch_bufs: Vec<Vec<u8>>,
    rx_batch_meta: Vec<(usize, SocketAddr)>,
    reassembled_buf: Vec<u8>,
    client_msg_scratch: ClientMessage,
    client_new_commands_scratch: Vec<String>,
    demo_players_scratch: Vec<PlayerState>,
    visible_enemies_scratch: Vec<i32>,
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
        let transport = UdpTransport::bind(bind_addr, UdpTransportConfig::server())?;
        let quicdl_policy = Arc::new(ServerQuicDlPolicy::default());
        let quicdl = if config.sv_quic_download {
            QuicDlServer::start(transport.as_std(), Arc::clone(&quicdl_policy) as _)
                .inspect_err(|err| tracing::warn!(%err, "QUIC pak downloads disabled"))
                .ok()
        } else {
            None
        };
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
        let mut bot_runtime = BotRuntime::new();
        bot_runtime.register_cvars(&mut cvars);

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
        bot_runtime.sync_from_cvars(&cvars);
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

        let demo_enabled = cvars.get_i32("sv_demoRecord").unwrap_or(1) != 0;
        let demo_max_mib = cvars
            .get_i32("sv_demoMaxMiB")
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(DEFAULT_DEMO_BUFFER_MAX_BYTES / (1024 * 1024))
            .clamp(1, 2048);
        let mut demo_buffer = RollingDemoBuffer::default();
        demo_buffer.set_enabled(demo_enabled);
        demo_buffer.set_max_bytes(demo_max_mib.saturating_mul(1024 * 1024));

        let fingerprint_enabled = cvars.get_i32("sv_fingerprintEnabled").unwrap_or(1) != 0;
        let fingerprint_auto_kick = cvars.get_i32("sv_fingerprintAutoKick").unwrap_or(0) != 0;
        let fingerprint_matcher = FingerprintMatcher {
            auto_kick_high_confidence: fingerprint_auto_kick,
            ..FingerprintMatcher::default()
        };
        let (fingerprints, fingerprint_store_path) = if config.fs_homepath.as_os_str().is_empty() {
            (FingerprintStore::default(), None)
        } else {
            let path = FingerprintStore::default_store_path(&config.fs_homepath);
            let store = FingerprintStore::load_or_default(
                &path,
                DEFAULT_RETENTION_DAYS,
                DEFAULT_MAX_FINGERPRINT_RECORDS,
            );
            (store, Some(path))
        };

        let interest_threads = thread::available_parallelism().map_or(1, |n| n.get().clamp(1, 8));
        let now = Instant::now();

        let mut state = ServerState {
            config,
            cvars,
            vfs,
            world: ServerWorld::default(),
            clients,
            client_index: HashMap::with_capacity(max_slots),
            active_client_count: 0,
            active_bot_count: 0,
            flat_baselines: Vec::new(),
            oob_cache: OobReplyCache {
                dirty: true,
                ..OobReplyCache::default()
            },
            async_log_writer: None,
            fingerprint_enabled,
            fingerprint_auto_kick,
            demo_cvars_dirty: false,
            bot_cvars_dirty: false,
            pure_manifest,
            mode: initial_mode,
            effective_etgold_message,
            startup_warnings,
            server_id: 1,
            snap_flag_server_bit: 0,
            checksum_feed,
            level_time_ms: 0,
            started_at: now,
            cmd_args: CmdArgs::tokenize(""),
            pending_console_cmds: VecDeque::new(),
            pending_drops: Vec::new(),
            open_files: HashMap::new(),
            next_file_handle: 1,
            tag_files: Vec::new(),
            sounds: Vec::new(),
            vm_cvar_handles: Vec::new(),
            vm_cvar_index: HashMap::new(),
            discoverable_maps_cache: DiscoverableMapsCache::new(),
            info_broadcast_coalescer: InfoBroadcastCoalescer::new(),
            rcon_redirect: None,
            master_dirty: false,
            fatal_game_error: None,
            territory_client_sync: HashMap::new(),
            territory_client_sync_dirty: Vec::new(),
            pending_territory_host_events: Vec::new(),
            quicdl_offer: quicdl.as_ref().map(QuicDlServer::offer),
            vehicle_defs: LoadedVehicleDefs::with_builtins(),
        };
        state.sync_info_configstrings();

        Ok(Self {
            transport,
            state,
            challenges: ChallengeTable::new(),
            master,
            rcon_guard: RconGuard::new(),
            oob_limiter: OobQueryLimiter::default(),
            interest_engine: InterestEngine::new(DEFAULT_CELL_SIZE, interest_threads),
            callvote: CallVoteManager::default(),
            territory_engine: None,
            territory_manifest: None,
            territory_last_input: HashMap::new(),
            territory_selected_spawns: HashMap::new(),
            territory_intermission: false,
            territory_match_started: false,
            territory_intermission_ready: BTreeSet::new(),
            territory_players_scratch: Vec::with_capacity(max_slots),
            world_bounds: WorldBoundsTracker::default(),
            world_bounds_players_scratch: Vec::with_capacity(max_slots),
            bot_runtime,
            suspicion: SuspicionTracker::default(),
            demo_buffer,
            admin_review: AdminReviewState::new(),
            fingerprints,
            fingerprint_matcher,
            fingerprint_store_path,
            fingerprint_persist_worker: None,
            fingerprint_eval_cursor: 0,
            last_fingerprint_purge_at: now,
            hosts: GameHostPair {
                classic: classic_game,
                native: native_game,
                active: initial_mode,
            },
            game_initialized: false,
            restart_time_ms: None,
            last_restart_frame: None,
            msg_writer: MsgWriter::new(MAX_MSGLEN),
            tx_buf: Vec::with_capacity(MAX_PACKETLEN + 64),
            tx_batch: Vec::with_capacity(MAX_BATCH_SIZE),
            tx_pool: Vec::with_capacity(MAX_BATCH_SIZE),
            download_rate: DownloadRateLimiter::default(),
            download_cursor: 0,
            quicdl,
            quicdl_policy,
            quicdl_players: Vec::new(),
            quicdl_server_id: None,
            rx_batch_bufs: (0..MAX_BATCH_SIZE)
                .map(|_| vec![0u8; MAX_PACKETLEN * 2])
                .collect(),
            rx_batch_meta: Vec::with_capacity(MAX_BATCH_SIZE),
            reassembled_buf: Vec::with_capacity(MAX_MSGLEN),
            client_msg_scratch: ClientMessage::default(),
            client_new_commands_scratch: Vec::with_capacity(8),
            demo_players_scratch: Vec::with_capacity(max_slots),
            visible_enemies_scratch: Vec::with_capacity(64),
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

    /// Active playable-area boundary enforcement tracker for the current map (#150).
    #[must_use]
    pub const fn world_bounds(&self) -> &WorldBoundsTracker {
        &self.world_bounds
    }

    /// Number of connected/primed/active clients (`O(1)` incremental count, #80).
    #[must_use]
    pub const fn active_client_count(&self) -> usize {
        self.state.active_client_count()
    }

    /// Number of active server-hosted bots (#156).
    #[must_use]
    pub const fn bot_count(&self) -> usize {
        self.state.active_bot_count()
    }

    /// Number of active human (non-bot) clients (#156).
    #[must_use]
    pub const fn human_client_count(&self) -> usize {
        self.state.human_client_count()
    }

    /// Read-only access to the server's native Bot AI runtime coordinator (#156–#162).
    #[must_use]
    pub const fn bot_runtime(&self) -> &BotRuntime {
        &self.bot_runtime
    }

    /// Mutable access to the server's native Bot AI runtime coordinator (#156–#162).
    #[must_use]
    pub fn bot_runtime_mut(&mut self) -> &mut BotRuntime {
        &mut self.bot_runtime
    }

    /// Active `ENAV1` navigation mesh for the current map, if loaded (#156).
    #[must_use]
    pub fn navmesh(&self) -> Option<&EgwNavMesh> {
        self.state.world.navmesh()
    }

    /// Active data-driven [`VehicleDefRegistry`] loaded from VFS for the current map (#168).
    #[must_use]
    pub fn vehicle_defs(&self) -> &VehicleDefRegistry {
        &self.state.vehicle_defs.registry
    }

    /// Override or inject an `ENAV1` navigation mesh for the current map (#156).
    pub fn set_navmesh(&mut self, navmesh: Option<EgwNavMesh>) {
        self.state.world.set_navmesh(navmesh);
        self.bot_runtime.sector_cache.clear();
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

    /// Active server-side callvote manager (scaled vote-kick, #81).
    #[must_use]
    pub const fn callvote(&self) -> &CallVoteManager {
        &self.callvote
    }

    /// Active Territory / Frontline / Conquest state machine for `.egw` territory maps (#53).
    #[must_use]
    pub fn territory_engine(&self) -> Option<&TerritoryEngine> {
        self.territory_engine.as_ref()
    }

    /// Mutable access to the active [`TerritoryEngine`] (#53).
    pub fn territory_engine_mut(&mut self) -> Option<&mut TerritoryEngine> {
        self.territory_engine.as_mut()
    }

    /// Privacy disclosure notice surfaced to players when fingerprinting is enabled (#82).
    #[must_use]
    pub const fn privacy_notice(&self) -> Option<&'static str> {
        if self.state.fingerprint_enabled {
            Some(PRIVACY_DISCLOSURE_NOTICE)
        } else {
            None
        }
    }

    /// Most recent routed spatial sound cues (exact if visible, quantized if occluded) for
    /// `slot_idx` (#71).
    #[must_use]
    pub fn last_routed_sounds(&self, slot_idx: usize) -> &[QuantizedSoundOrigin] {
        self.state
            .clients
            .get(slot_idx)
            .and_then(Option::as_ref)
            .map_or(&[], |c| c.routed_sounds.as_slice())
    }

    fn build_map_descriptor(
        &mut self,
        name: &str,
        is_egw_world: bool,
        uses_vehicles: bool,
    ) -> MapDescriptor {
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
            is_egw_world,
            max_clients,
            max_entities: CLASSIC_MAX_GENTITIES,
            gametype,
            uses_vehicles,
        };
        if desc.required_mode() == EtGoldServerMode::Native {
            desc.max_entities = NATIVE_MAX_GENTITIES;
        }
        desc
    }

    /// Describe `name` for a map change (`map` command or startup `+map`), auto-detecting
    /// ETGold World (`.egw`) maps and `vehicle_spawn` entities in both `.egw` and `.bsp` maps
    /// (#50, #73).
    ///
    /// As in ET, the latched `sv_maxclients` and `g_gametype` take effect on the map change, so
    /// `set sv_maxclients 128; map oasis` enters Native mode and a later `set sv_maxclients 32;
    /// map oasis` returns to Classic. An ETGold World (`maps/<name>.egw`) or any map containing
    /// `vehicle_spawn` entities is always Native.
    pub fn map_descriptor(&mut self, name: &str) -> MapDescriptor {
        let egw_path = format!("maps/{name}.egw");
        let is_egw_world = self.state.vfs.exists_discoverable(&egw_path);
        let uses_vehicles = if is_egw_world {
            self.state
                .vfs
                .read_discoverable_bytes(&egw_path)
                .ok()
                .and_then(|bytes| {
                    let text = etgold_vfs::decode_et_text(&bytes);
                    EgwManifest::parse(&text).ok()
                })
                .is_some_and(|manifest| !parse_vehicle_spawns(&manifest.entity_string).is_empty())
        } else {
            let bsp_path = format!("maps/{name}.bsp");
            self.state
                .vfs
                .read_discoverable_bytes(&bsp_path)
                .ok()
                .and_then(|bytes| {
                    let lump = bsp_entity_lump_slice(&bytes)?;
                    let entity_text = etgold_vfs::decode_et_text(lump);
                    Some(!parse_vehicle_spawns(&entity_text).is_empty())
                })
                .unwrap_or(false)
        };
        self.build_map_descriptor(name, is_egw_world, uses_vehicles)
    }

    /// Load a map by name from VFS in a single pass (#134): reads and decompresses the `.egw` or
    /// `.bsp` archive once via [`load_map_payload_once`], derives the [`MapDescriptor`] (applying
    /// latched `sv_maxclients` / `g_gametype` and auto-detecting ETGold World / `vehicle_spawn`
    /// entities), and initializes the collision world and game module.
    pub fn load_map_by_name(&mut self, name: &str) -> Result<(), ServerError> {
        self.state.vfs.clear_referenced_paks();
        let payload = load_map_payload_once(&self.state.vfs, name)?;
        let desc = self.build_map_descriptor(name, payload.is_egw_world(), payload.has_vehicles());
        self.load_map_with_preloaded(&desc, payload)
    }

    /// Load a map from the VFS by [`MapDescriptor`] (resolving ETGold World `.egw` when
    /// `descriptor.is_egw_world` or `maps/<name>.egw` is present, otherwise IBSP v47 `.bsp`),
    /// decide Classic vs Native mode (#50, #73), disconnect legacy clients on Classic -> Native
    /// transitions (#50), and initialize the game module.
    pub fn load_map_from_vfs(&mut self, descriptor: &MapDescriptor) -> Result<(), ServerError> {
        let egw_path = format!("maps/{}.egw", descriptor.name);
        if descriptor.is_egw_world && !self.state.vfs.exists_discoverable(&egw_path) {
            return Err(ServerError::MapNotFound(descriptor.name.clone()));
        }
        self.state.vfs.clear_referenced_paks();
        let payload = load_map_payload_once(&self.state.vfs, &descriptor.name)?;
        self.load_map_with_preloaded(descriptor, payload)
    }

    /// Initialize a map from an already-read [`PreloadedMapPayload`] without re-reading or
    /// re-decompressing the map archive from VFS (#134).
    pub fn load_map_with_preloaded(
        &mut self,
        descriptor: &MapDescriptor,
        payload: PreloadedMapPayload,
    ) -> Result<(), ServerError> {
        match payload {
            PreloadedMapPayload::Egw {
                manifest,
                has_vehicles,
                ..
            } => {
                let mut tile_data = Vec::with_capacity(manifest.tiles.len());
                for tile in &manifest.tiles {
                    let bytes =
                        self.state.vfs.read_bytes(&tile.height_path).or_else(|_| {
                            self.state.vfs.read_discoverable_bytes(&tile.height_path)
                        })?;
                    let decoded = EgwHeightfieldTileData::decode_ehf(&bytes)
                        .map_err(|err| ServerError::Config(err.to_string()))?;
                    let mut hf_data = EgwHeightfieldData::new(tile.clone(), decoded);
                    let cutout_path =
                        etgold_bsp::EgwHeightfieldCutoutMask::vfs_path_for_tile(&tile.height_path);
                    if let Ok(cutout_bytes) = self
                        .state
                        .vfs
                        .read_bytes(&cutout_path)
                        .or_else(|_| self.state.vfs.read_discoverable_bytes(&cutout_path))
                    {
                        hf_data = hf_data.with_ecm1_cutout(&cutout_bytes);
                    }
                    tile_data.push(hf_data);
                }
                let world = EgwCollisionWorld::from_manifest(&manifest, tile_data);
                let mut egw_desc = descriptor.clone();
                egw_desc.is_egw_world = true;
                egw_desc.uses_vehicles = egw_desc.uses_vehicles || has_vehicles;
                egw_desc.max_entities = egw_desc.max_entities.max(NATIVE_MAX_GENTITIES);
                self.load_map_with_world_inner(&egw_desc, Box::new(world), Some(&manifest))
            }
            PreloadedMapPayload::Bsp {
                bsp,
                raw_entities,
                has_vehicles,
                ..
            } => {
                let world = IbspCollisionWorld::from_bsp(&bsp, raw_entities);
                if has_vehicles && !descriptor.uses_vehicles {
                    let mut bsp_desc = descriptor.clone();
                    bsp_desc.uses_vehicles = true;
                    bsp_desc.max_entities = bsp_desc.max_entities.max(NATIVE_MAX_GENTITIES);
                    return self.load_map_with_world(&bsp_desc, Box::new(world));
                }
                self.load_map_with_world(descriptor, Box::new(world))
            }
        }
    }

    /// Load a map using an explicit [`CollisionWorld`] (useful for unit/integration tests and
    /// future ETGold World `.egw` loaders), enforcing all #50 mode-gating transitions and
    /// automatically selecting the Classic or Native [`GameHost`] for the map.
    pub fn load_map_with_world(
        &mut self,
        descriptor: &MapDescriptor,
        collision: Box<dyn CollisionWorld>,
    ) -> Result<(), ServerError> {
        self.load_map_with_world_inner(descriptor, collision, None)
    }

    fn load_map_with_world_inner(
        &mut self,
        descriptor: &MapDescriptor,
        collision: Box<dyn CollisionWorld>,
        egw_manifest: Option<&EgwManifest>,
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

        // Prevent cross-map evidence clip contamination (#77), clear any active vote (#81), and
        // reset any active territory mode engine (#53).
        self.demo_buffer.clear();
        self.callvote.reset(&mut self.state);
        self.territory_engine = None;
        self.territory_manifest = None;
        self.territory_last_input.clear();
        self.territory_selected_spawns.clear();
        self.territory_intermission = false;
        self.territory_match_started = false;
        self.territory_intermission_ready.clear();
        self.state.clear_territory_client_syncs();
        self.state.pending_territory_host_events.clear();
        self.world_bounds.set_policy(None);

        // Classic -> Native transition (#50, #70, plan §3.4): disconnect every connected legacy or
        // Native-incompatible client with a reliable `disconnect "<message>"` command BEFORE
        // switching map state (so the packet is still encoded with their Classic profile).
        if prev_mode == EtGoldServerMode::Classic && next_mode == EtGoldServerMode::Native {
            let reason = self.state.effective_etgold_message.clone();
            let min_ver = self.state.config.etgold_min_version;
            let to_drop: Vec<usize> = self
                .state
                .clients
                .iter()
                .enumerate()
                .filter_map(|(idx, slot)| {
                    let c = slot.as_ref()?;
                    (!c.is_bot
                        && ServerState::is_live_client_state(c.state)
                        && !c.is_native_compatible(min_ver))
                    .then_some(idx)
                })
                .collect();
            for slot_idx in to_drop {
                let addr = self.state.clients[slot_idx].as_ref().map(|c| c.addr);
                if self.drop_client_slot(slot_idx, &reason, now) {
                    tracing::info!(
                        client_num = slot_idx,
                        ?addr,
                        map = %descriptor.name,
                        "dropped legacy/incompatible client on Classic -> Native map change"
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
        self.state.flat_baselines.clear();
        self.state.world.replace_map(&descriptor.name, collision);
        let bounds_entity_string = egw_manifest
            .map(|m| m.entity_string.as_str())
            .unwrap_or_else(|| self.state.world.collision().entity_string());
        self.world_bounds
            .set_policy(WorldBoundsPolicy::from_entity_string(bounds_entity_string));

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
            for slot_idx in target_slots..self.state.clients.len() {
                let _ = self.drop_client_slot(
                    slot_idx,
                    "Server switched to a map with fewer player slots",
                    now,
                );
                self.state.remove_client_slot(slot_idx);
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

        // Reset remaining connected (ETGold or Classic) clients for the new map gamestate and
        // switch their wire `ProtocolProfile` in lockstep with the new map's mode (#70).
        let mut surviving_slots = Vec::new();
        for (slot_idx, slot) in self.state.clients.iter_mut().enumerate() {
            if let Some(client) = slot.as_mut()
                && ServerState::is_live_client_state(client.state)
            {
                let is_bot = client.is_bot;
                client.reset_for_map_change();
                client.update_profile_for_mode(next_mode);
                if is_bot {
                    client.state = ClientSlotState::Active;
                    client.gamestate_sent = true;
                    client.pure_verified = true;
                    client.ping_ms = BOT_STATUS_PING_MS;
                } else {
                    client.pure_verified = !self.state.config.sv_pure;
                }
                surviving_slots.push((slot_idx, is_bot));
            }
        }

        // Discover and publish active data-driven vehicle definitions from VFS for Native maps
        // before `GAME_INIT` so `NativeVehicleGameHost` and clients receive identical IDs, paths,
        // hashes, and `sv_pure` referenced paks (#168).
        if next_mode == EtGoldServerMode::Native {
            let loaded_defs = LoadedVehicleDefs::load_from_vfs(&self.state.vfs);
            let mut cs_updates = Vec::new();
            {
                let vehicle_ent_str = egw_manifest
                    .map(|m| m.entity_string.as_str())
                    .unwrap_or_else(|| self.state.world.collision().entity_string());
                loaded_defs.publish_configstrings(vehicle_ent_str, |idx, val| {
                    cs_updates.push((idx, val.to_owned()));
                });
            }
            for (idx, val) in cs_updates {
                self.state.world.set_configstring(idx, &val);
            }
            self.state.vehicle_defs = loaded_defs;
        } else {
            self.state.vehicle_defs = LoadedVehicleDefs::with_builtins();
        }

        self.state.info_broadcast_coalescer.begin_batch();
        let init_res = self.hosts.active_mut().init(
            self.state.level_time_ms,
            self.state.checksum_feed,
            false,
            &mut self.state,
        );
        let pending_info = self.state.info_broadcast_coalescer.end_batch();
        if !pending_info.is_empty() {
            self.state.flush_info_configstrings(pending_info);
        }
        init_res?;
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
        self.state.rebuild_flat_baselines();
        self.state
            .pure_manifest
            .refresh_referenced_from_vfs(&self.state.vfs);
        self.state.sync_info_configstrings();
        self.init_territory_engine_if_applicable(egw_manifest, &descriptor.name);
        let navmesh = load_navmesh_from_vfs(&self.state.vfs, &descriptor.name);
        if let Some(ref nav) = navmesh {
            tracing::info!(
                map = %descriptor.name,
                polys = nav.total_polys(),
                offmesh = nav.offmesh_links.len(),
                "loaded ENAV1 navmesh for native bot AI"
            );
        }
        self.state.world.set_navmesh(navmesh);
        let bot_entity_string = egw_manifest
            .map(|m| m.entity_string.as_str())
            .unwrap_or_else(|| self.state.world.collision().entity_string());
        self.bot_runtime.on_map_change(
            &descriptor.name,
            bot_entity_string,
            descriptor.gametype,
            self.territory_engine.is_some(),
            &self.state.vfs,
        );

        // Re-register surviving clients with the newly initialized game host (matching
        // `SV_SpawnServer` `GAME_CLIENT_CONNECT(..., firstTime = false)`), calibrate their timing
        // guards to the settled `level_time_ms` (#72), and send the new map's gamestate (#66).
        let settled_time_ms = self.state.level_time_ms;
        for (slot_idx, is_bot) in surviving_slots {
            if let Some(client) = self.state.clients[slot_idx].as_mut() {
                client.timing_guard.reset_for_active(settled_time_ms);
            }
            match self.hosts.active_mut().client_connect(
                slot_idx as i32,
                false,
                is_bot,
                &mut self.state,
            ) {
                Ok(None) => {
                    if is_bot {
                        self.seed_initial_territory_sync_for_client(slot_idx);
                        let _ = self
                            .hosts
                            .active_mut()
                            .client_begin(slot_idx as i32, &mut self.state);
                        self.sync_bot_team_and_class(slot_idx, now);
                    } else {
                        self.send_gamestate_to_client(slot_idx, now);
                    }
                }
                Ok(Some(reason)) => {
                    let _ = self.drop_client_slot(slot_idx, &reason, now);
                }
                Err(err) => {
                    tracing::warn!(
                        client_num = slot_idx,
                        %err,
                        "GAME_CLIENT_CONNECT failed for surviving client after map change"
                    );
                    let reason = format!("Reconnect failed on map change: {err}");
                    let _ = self.drop_client_slot(slot_idx, &reason, now);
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

    /// Drain incoming UDP datagrams (bounded and scaled by `max_clients`), process OOB and
    /// sequenced client messages, step the game frame, evaluate combat suspicion/votes, emit
    /// snapshots/downloads, and send due master heartbeats.
    pub fn tick(&mut self, dt_ms: i32, now: Instant) -> Result<(), ServerError> {
        if self.shutting_down {
            return Ok(());
        }

        self.sync_runtime_cvars_if_dirty();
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
        self.tick_bots(dt_ms, now);
        self.hosts
            .active_mut()
            .run_frame(self.state.level_time_ms, &mut self.state)?;
        self.drain_and_evaluate_combat_events();
        self.tick_territory(dt_ms);
        self.tick_world_bounds(dt_ms);
        if self.callvote.is_active() {
            let active = self.state.active_client_count();
            self.callvote
                .tick(self.state.level_time_ms, active, &mut self.state);
        }
        self.process_pending_drops(now);

        // Passive suspicion decay once per second (every 20 ticks at 20 Hz, #81).
        if self.frame_count.is_multiple_of(20) {
            self.suspicion.decay_all(self.state.level_time_ms);
        }
        self.periodic_fingerprint_maintenance(now);

        self.expire_zombies_and_timeouts(now);
        self.sync_quicdl_policy();

        // Fetch `snapshot_entities_with_meta()` ONCE per tick and share it between
        // `record_demo_frame` and `send_client_messages_with_entries` (#77).
        let has_snapshot_clients = self.state.clients.iter().flatten().any(|c| {
            !c.is_bot
                && matches!(c.state, ClientSlotState::Primed | ClientSlotState::Active)
                && !c.has_unsent_fragments()
        });
        let need_demo = self.demo_buffer.is_enabled() && self.state.active_client_count() > 0;
        let snapshot_entries = if has_snapshot_clients || need_demo {
            self.hosts.active().snapshot_entities_with_meta()
        } else {
            Vec::new()
        };
        if need_demo {
            self.record_demo_frame(&snapshot_entries);
        }
        self.send_client_messages_with_entries(now, &snapshot_entries);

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
        self.sync_runtime_cvars_if_dirty();
        out
    }

    fn sync_runtime_cvars_if_dirty(&mut self) {
        self.fingerprint_matcher.auto_kick_high_confidence = self.state.fingerprint_auto_kick;
        if self.state.bot_cvars_dirty {
            self.state.bot_cvars_dirty = false;
            self.bot_runtime.sync_from_cvars(&self.state.cvars);
        }
        if !self.state.demo_cvars_dirty {
            return;
        }
        self.state.demo_cvars_dirty = false;
        let enabled = self.state.cvars.get_i32("sv_demoRecord").unwrap_or(1) != 0;
        let max_mib = self
            .state
            .cvars
            .get_i32("sv_demoMaxMiB")
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(DEFAULT_DEMO_BUFFER_MAX_BYTES / (1024 * 1024))
            .clamp(1, 2048);
        self.demo_buffer.set_enabled(enabled);
        self.demo_buffer
            .set_max_bytes(max_mib.saturating_mul(1024 * 1024));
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

    /// Idempotently disconnect and zombie a single client slot, capturing a final fingerprint
    /// estimate (#82), notifying `qagame` once when initialized, transmitting reliable
    /// `disconnect "<reason>"` datagrams, updating the `O(1)` lookup index / active count (#80),
    /// and cleaning up suspicion, admin review, and active kick vote state (#81).
    fn drop_client_slot(&mut self, slot_idx: usize, reason: &str, now: Instant) -> bool {
        let Some((addr, qport, is_bot)) = self
            .state
            .clients
            .get(slot_idx)
            .and_then(Option::as_ref)
            .and_then(|c| {
                ServerState::is_live_client_state(c.state).then_some((
                    c.addr,
                    c.netchan.qport,
                    c.is_bot,
                ))
            })
        else {
            return false;
        };
        if !is_bot && self.state.fingerprint_enabled {
            self.update_client_fingerprint(slot_idx, current_unix_epoch_secs(), false);
        }
        if self.game_initialized {
            let _ = self
                .hosts
                .active_mut()
                .client_disconnect(slot_idx as i32, &mut self.state);
        }
        if is_bot {
            self.bot_runtime.on_bot_removed(slot_idx);
            self.state.remove_client_slot(slot_idx);
        } else {
            if let Some(Some(client)) = self.state.clients.get_mut(slot_idx) {
                let dgrams = client.drop_with_reason(reason, now);
                for d in dgrams {
                    let _ = self.transport.send_to(&d, addr);
                }
                client.download = None;
            }
            self.state
                .mark_client_zombie_in_index(slot_idx, addr, qport, true);
            self.bot_runtime.quota_dirty = true;
        }
        self.territory_last_input.remove(&slot_idx);
        self.territory_selected_spawns.remove(&slot_idx);
        self.territory_intermission_ready.remove(&slot_idx);
        self.state.remove_territory_client_sync(slot_idx as i32);
        self.world_bounds.forget_player(slot_idx as i32);
        if let Some(engine) = self.territory_engine.as_mut() {
            let _ = engine.fireteams.leave_fireteam(slot_idx as i32);
            self.publish_fireteam_configstrings();
        }
        self.suspicion.remove_client(slot_idx as i32);
        self.admin_review.remove_client(slot_idx as i32);
        let remaining_active = self.state.active_client_count();
        self.callvote
            .client_disconnected(slot_idx as i32, remaining_active, &mut self.state);
        true
    }

    fn is_client_slot_live_and_undropped(&self, slot_idx: usize) -> bool {
        let live = self
            .state
            .clients
            .get(slot_idx)
            .and_then(Option::as_ref)
            .is_some_and(|c| ServerState::is_live_client_state(c.state));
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
            let map_display = if self.state.world.map_name.is_empty() {
                "empty"
            } else {
                &self.state.world.map_name
            };
            let mut out = format!(
                "map: {map_display} (mode: {})\nnum score ping name address\n",
                self.state.mode
            );
            for client in self.state.clients.iter().flatten() {
                if matches!(
                    client.state,
                    ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active
                ) {
                    let addr_display = if client.is_bot {
                        "BOT".to_owned()
                    } else {
                        client.addr.to_string()
                    };
                    out.push_str(&format!(
                        "{:<3} {:<5} {:<4} {} {}\n",
                        client.client_num,
                        client.score,
                        client.ping_ms,
                        client.name(),
                        addr_display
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
            return match self.load_map_by_name(&map_name) {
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
                    if ((cur_gs == 4 || cur_gs == 3) || (cur_gs == 5 && req_gs != 4)) && not_warmup
                    {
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
                return match self.load_map_by_name(&next_name) {
                    Ok(()) => format!("Loaded map {next_name}\n"),
                    Err(err) => format!("Failed to load map {next_name}: {err}\n"),
                };
            }
            return "No nextmap configured.\n".to_owned();
        }
        if cmd.eq_ignore_ascii_case("review") || cmd.eq_ignore_ascii_case("review_list") {
            let flagged = self.admin_review.flagged_players();
            if flagged.is_empty() {
                return "No flagged players in review queue.\n".to_owned();
            }
            let mut out = String::from("slot score  clips reports name\n");
            for entry in flagged {
                let clips: Vec<String> = entry.clip_ids.iter().map(u64::to_string).collect();
                let _ = writeln!(
                    out,
                    "{:<4} {:<6.1} [{}] ({}) {}",
                    entry.client_num,
                    entry.suspicion_score,
                    clips.join(","),
                    entry.reports.len(),
                    entry.player_name
                );
            }
            return out;
        }
        if cmd.eq_ignore_ascii_case("review_clip") {
            if args.argc() < 2 {
                return "Usage: review_clip <clip_id> [save]\n".to_owned();
            }
            let Ok(clip_id) = args.argv(1).parse::<u64>() else {
                return "Invalid clip_id.\n".to_owned();
            };
            let Some(clip) = self.admin_review.clip(clip_id) else {
                return format!("Evidence clip #{clip_id} not found.\n");
            };
            let mut out = format!(
                "Clip #{}: slot={} map={} window={}..{}ms frames={} bytes={} reason=\"{}\"\n",
                clip.clip_id,
                clip.subject_client,
                clip.map_name,
                clip.start_time_ms,
                clip.end_time_ms,
                clip.frames.len(),
                clip.estimated_bytes(),
                clip.reason
            );
            if args.argc() >= 3
                && args.argv(2).eq_ignore_ascii_case("save")
                && let Some(home_dir) = self.state.home_game_dir()
            {
                let path = home_dir
                    .join("evidence_clips")
                    .join(format!("clip_{clip_id}.egcl"));
                let _ = clip.flush_to_path_async(path.clone());
                let _ = writeln!(out, "Queued async clip flush to {}", path.display());
            }
            return out;
        }
        if cmd.eq_ignore_ascii_case("review_clear") {
            if args.argc() < 2 {
                return "Usage: review_clear <slot>\n".to_owned();
            }
            let Ok(target_slot) = args.argv(1).parse::<i32>() else {
                return "Invalid client slot.\n".to_owned();
            };
            let cleared = self.admin_review.clear_flag(target_slot);
            self.suspicion.clear_flag(target_slot);
            return if cleared {
                format!("Cleared review flag for client {target_slot}.\n")
            } else {
                format!("Client {target_slot} was not flagged.\n")
            };
        }
        if cmd.eq_ignore_ascii_case("spectate_flag") {
            if args.argc() < 2 {
                return "Usage: spectate_flag <admin_slot> [target_slot|next|off]\n".to_owned();
            }
            let Ok(admin_slot) = args.argv(1).parse::<i32>() else {
                return "Invalid admin slot.\n".to_owned();
            };
            let target = if args.argc() < 3 || args.argv(2).eq_ignore_ascii_case("off") {
                None
            } else if args.argv(2).eq_ignore_ascii_case("next") {
                self.admin_review
                    .flagged_players()
                    .first()
                    .map(|entry| entry.client_num)
            } else {
                match args.argv(2).parse::<i32>() {
                    Ok(t) => Some(t),
                    Err(_) => return "Invalid target slot.\n".to_owned(),
                }
            };
            self.admin_review
                .set_first_person_spectate(admin_slot, target);
            return match target {
                Some(t) => format!("Admin {admin_slot} now spectating flagged client {t}.\n"),
                None => format!("Cleared first-person spectate target for admin {admin_slot}.\n"),
            };
        }
        if cmd.eq_ignore_ascii_case("fp_list") || cmd.eq_ignore_ascii_case("fp_bans") {
            let now_epoch = current_unix_epoch_secs();
            let bans = self.fingerprints.active_bans(now_epoch);
            let mut out = format!(
                "Fingerprints stored: {} (active bans: {})\n",
                self.fingerprints.len(),
                bans.len()
            );
            for (id, fp) in bans {
                let _ = writeln!(
                    out,
                    "  {id} subnet={} expires={} clip={:?} names=[{}]",
                    fp.network.subnet.to_bucket_string(),
                    fp.ban_expires_epoch_secs.unwrap_or(0),
                    fp.evidence_clip_id,
                    fp.identity.names.join(", ")
                );
            }
            return out;
        }
        if cmd.eq_ignore_ascii_case("fp_ban") {
            if args.argc() < 2 {
                return "Usage: fp_ban <slot_or_record_id> [days] [clip_id]\n".to_owned();
            }
            let target = args.argv(1).to_owned();
            let days = if args.argc() >= 3 {
                args.argv(2)
                    .parse::<u64>()
                    .unwrap_or(DEFAULT_FP_BAN_DAYS)
                    .clamp(1, 3650)
            } else {
                DEFAULT_FP_BAN_DAYS
            };
            let clip_id = if args.argc() >= 4 {
                args.argv(3).parse::<u64>().ok()
            } else {
                None
            };
            let now_epoch = current_unix_epoch_secs();
            let expires = now_epoch.saturating_add(days.saturating_mul(SECS_PER_DAY));
            let resolved_slot = target.parse::<usize>().ok().filter(|&idx| {
                self.state
                    .clients
                    .get(idx)
                    .and_then(Option::as_ref)
                    .is_some_and(|c| ServerState::is_live_client_state(c.state))
            });
            let record_id = if let Some(slot_idx) = resolved_slot {
                self.update_client_fingerprint(slot_idx, now_epoch, false);
                self.state.clients[slot_idx]
                    .as_ref()
                    .and_then(|c| c.fingerprint_id.clone())
            } else {
                Some(target.clone())
            };
            let Some(record_id) = record_id else {
                return format!("No fingerprint record associated with '{target}'.\n");
            };
            if !self
                .fingerprints
                .set_ban(&record_id, Some(expires), clip_id)
            {
                return format!("Fingerprint record '{record_id}' not found.\n");
            }
            self.persist_fingerprints();
            if let Some(slot_idx) = resolved_slot {
                let _ = self.drop_client_slot(slot_idx, "Banned from server", now);
            }
            return format!("Banned fingerprint '{record_id}' for {days} day(s).\n");
        }
        if cmd.eq_ignore_ascii_case("fp_unban") {
            if args.argc() < 2 {
                return "Usage: fp_unban <record_id>\n".to_owned();
            }
            let record_id = args.argv(1).to_owned();
            if !self.fingerprints.set_ban(&record_id, None, None) {
                return format!("Fingerprint record '{record_id}' not found.\n");
            }
            self.persist_fingerprints();
            return format!("Cleared ban on fingerprint '{record_id}'.\n");
        }
        if cmd.eq_ignore_ascii_case("fp_export") {
            if args.argc() < 3 {
                return "Usage: fp_export <record_id> <shared_secret> [reason]\n".to_owned();
            }
            let record_id = args.argv(1);
            let secret = args.argv(2);
            let reason = if args.argc() >= 4 {
                args.args_from(3)
            } else {
                "banned".to_owned()
            };
            let Some(fp) = self.fingerprints.get(record_id) else {
                return format!("Fingerprint record '{record_id}' not found.\n");
            };
            let expires = fp.ban_expires_epoch_secs.unwrap_or_else(|| {
                current_unix_epoch_secs().saturating_add(DEFAULT_FP_BAN_DAYS * SECS_PER_DAY)
            });
            let entry = SharedBanEntry::from_fingerprint(fp, secret.as_bytes(), reason, expires);
            return format!(
                "SharedBanEntry record={record_id} subnet_hash={} handshake_hash={} \
                 clock_skew={} input_step={} clip={:?} expires={}\n",
                entry.subnet_hash,
                entry.handshake_hash,
                entry.clock_skew_hashes.is_some(),
                entry.input_step_hashes.is_some(),
                entry.evidence_clip_id,
                entry.expires_epoch_secs
            );
        }
        if cmd.eq_ignore_ascii_case("fp_purge") {
            let purged = self.fingerprints.purge_expired(current_unix_epoch_secs());
            if purged > 0 {
                self.persist_fingerprints();
            }
            return format!("Purged {purged} expired fingerprint record(s).\n");
        }

        if cmd.eq_ignore_ascii_case("addbot") || cmd.eq_ignore_ascii_case("kickbots") {
            let parsed = match parse_bot_command(trimmed) {
                Ok(c) => c,
                Err(err) => return format!("{err}\n"),
            };
            let max_clients = self.state.effective_max_clients();
            let occupied: Vec<bool> = (0..max_clients)
                .map(|i| {
                    self.state
                        .clients
                        .get(i)
                        .and_then(Option::as_ref)
                        .is_some_and(|c| c.state != ClientSlotState::Free)
                })
                .collect();
            let (human_axis, human_allies) = self.count_human_teams();
            let is_add = matches!(parsed, BotCommand::AddBot { .. });
            match self.bot_runtime.manager.execute_command(
                parsed,
                max_clients,
                human_axis,
                human_allies,
                &occupied,
            ) {
                Ok(res) => {
                    if is_add {
                        let mut lines = String::new();
                        for spawned in res.added {
                            let name = spawned.name.clone();
                            let slot = spawned.client_num;
                            let team = spawned.team;
                            let class = spawned.class;
                            match self.spawn_bot_slot(spawned, now) {
                                Ok(()) => {
                                    let _ = writeln!(
                                        lines,
                                        "Added bot '{name}' in slot {slot} ({team:?}/{class:?})."
                                    );
                                }
                                Err(err) => {
                                    let _ = writeln!(lines, "Failed to add bot '{name}': {err}");
                                }
                            }
                        }
                        return lines;
                    }
                    let mut count = 0usize;
                    for slot in res.kicked {
                        if self.drop_client_slot(slot, "Bot kicked", now) {
                            count += 1;
                        }
                    }
                    return format!("Kicked {count} bot(s).\n");
                }
                Err(err) => return format!("{err}\n"),
            }
        }
        if cmd.eq_ignore_ascii_case("bot_status") {
            return self.format_bot_status();
        }
        if cmd.eq_ignore_ascii_case("bot_debug") {
            if args.argc() >= 2 {
                let raw = args.args_from(1);
                match BotDebugConfig::parse_command_arg(&raw) {
                    Ok(cfg) => {
                        self.bot_runtime.scheduler.config.debug = cfg;
                        let _ = self
                            .state
                            .cvars
                            .force_set("bot_debug", &cfg.mask.to_string());
                        return format!(
                            "bot_debug set to 0x{:x} ({})\n",
                            cfg.mask,
                            self.bot_runtime.scheduler.telemetry().summary_line()
                        );
                    }
                    Err(err) => return format!("{err}\n"),
                }
            }
            let mask = self.bot_runtime.scheduler.config.debug.mask;
            let telem = self.bot_runtime.scheduler.telemetry();
            let mut out = format!("bot_debug mask=0x{mask:x}\n{}\n", telem.summary_line());
            for ev in telem.stuck_events().iter().rev().take(8) {
                let _ = writeln!(
                    out,
                    "  stuck tick={} slot={} tier={} pos=({:.0},{:.0},{:.0})",
                    ev.tick, ev.client_num, ev.recovery_tier, ev.pos.x, ev.pos.y, ev.pos.z
                );
            }
            return out;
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

    /// Perform a clean server shutdown: notify clients, persist fingerprints, shut down the game
    /// module, flush async log writers, and emit `heartbeat flatline\n` to every configured master
    /// server.
    pub fn shutdown(&mut self, now: Instant) {
        if self.shutting_down {
            return;
        }
        self.shutting_down = true;
        for slot_idx in 0..self.state.clients.len() {
            let _ = self.drop_client_slot(slot_idx, "Server quit", now);
        }
        self.callvote.clear_local();
        self.persist_fingerprints();
        self.flush_fingerprint_persistence();
        if self.game_initialized {
            self.hosts.active_mut().shutdown(false, &mut self.state);
            self.game_initialized = false;
        }
        let open_handles: Vec<i32> = self.state.open_files.keys().copied().collect();
        for handle in open_handles {
            self.state.fs_close(handle);
        }
        self.state.shutdown_async_log_writer();
        self.sync_master_if_dirty();
        for (target, pkt) in self.master.build_shutdown_packets() {
            let _ = self.transport.send_to(&pkt, target);
        }
        self.quicdl = None;
        tracing::info!("ETGold dedicated server shut down cleanly");
    }

    /// Returns `true` if [`Self::shutdown`] has been invoked.
    #[must_use]
    pub const fn is_shutting_down(&self) -> bool {
        self.shutting_down
    }

    fn poll_network(&mut self, now: Instant) {
        let max_datagrams =
            MAX_DATAGRAMS_PER_FRAME.max(self.state.effective_max_clients().saturating_mul(32));
        let mut processed = 0usize;
        while processed < max_datagrams && !self.quicdl_routing() {
            let batch_cap = (max_datagrams - processed).min(self.rx_batch_bufs.len());
            let count = match self.transport.recv_batch(
                &mut self.rx_batch_bufs[..batch_cap],
                &mut self.rx_batch_meta,
            ) {
                Ok(0) => break,
                Ok(n) => n,
                Err(err) => {
                    tracing::debug!(%err, "UDP batch receive error");
                    break;
                }
            };
            for i in 0..count {
                let (len, from) = self.rx_batch_meta[i];
                if len == 0 {
                    continue;
                }
                let pkt = std::mem::take(&mut self.rx_batch_bufs[i]);
                let slice = &pkt[..len.min(pkt.len())];
                if self
                    .quicdl
                    .as_mut()
                    .is_some_and(|quicdl| quicdl.intercept(slice, from))
                {
                    // QUIC datagram for QuicDL (the router reads the socket from now on).
                } else if is_oob_packet(slice) {
                    self.handle_oob_packet(slice, from, now);
                } else {
                    self.handle_client_packet(slice, from, now);
                }
                self.rx_batch_bufs[i] = pkt;
            }
            processed += count;
            if count < batch_cap {
                break;
            }
        }
        // Once QuicDL routes the socket, game datagrams arrive in order through its queue.
        while processed < max_datagrams {
            let Some((pkt, from)) = self.quicdl.as_ref().and_then(QuicDlServer::recv_game) else {
                break;
            };
            if is_oob_packet(&pkt) {
                self.handle_oob_packet(&pkt, from, now);
            } else {
                self.handle_client_packet(&pkt, from, now);
            }
            processed += 1;
        }
    }

    /// Whether QuicDL's router reads the game socket (see [`QuicDlServer`]).
    fn quicdl_routing(&self) -> bool {
        self.quicdl.as_ref().is_some_and(QuicDlServer::is_routing)
    }

    /// Publishes connected players, offered paks and limits to the QuicDL workers.
    fn sync_quicdl_policy(&mut self) {
        if self.quicdl.is_none() {
            return;
        }
        let config = &self.state.config;
        self.quicdl_policy.set_limits(
            config.sv_quic_download && config.sv_allow_download,
            config.sv_dl_rate,
        );
        let players: Vec<QuicDlPlayer> = self
            .state
            .clients
            .iter()
            .enumerate()
            .filter_map(|(slot, client)| {
                let client = client
                    .as_ref()
                    .filter(|c| !c.is_bot && ServerState::is_live_client_state(c.state))?;
                Some((
                    u16::try_from(slot).ok()?,
                    client.addr.ip(),
                    client.challenge,
                ))
            })
            .collect();
        if players != self.quicdl_players {
            self.quicdl_policy.set_players(&players);
            self.quicdl_players = players;
        }
        if self.quicdl_server_id != Some(self.state.server_id) {
            self.quicdl_policy
                .set_manifest(self.state.pure_manifest.clone());
            self.quicdl_server_id = Some(self.state.server_id);
        }
    }

    fn send_cached_info_response(&mut self, challenge: Option<&str>, to: SocketAddr) {
        self.state.refresh_oob_cache();
        self.tx_buf.clear();
        self.tx_buf.extend_from_slice(&OOB_HEADER);
        self.tx_buf.extend_from_slice(b"infoResponse\n");
        let base_start = self.tx_buf.len();
        self.tx_buf
            .extend_from_slice(self.state.oob_cache.info_base.as_bytes());
        if let Some(ch) = challenge.filter(|c| is_valid_oob_challenge(c)) {
            let suffix_len = 11 + ch.len(); // `\challenge\` + ch
            if self.tx_buf.len() + suffix_len <= MAX_PACKETLEN {
                self.tx_buf.extend_from_slice(b"\\challenge\\");
                self.tx_buf.extend_from_slice(ch.as_bytes());
            }
        }
        truncate_oob_infostring(&mut self.tx_buf, base_start, MAX_PACKETLEN);
        let _ = self.transport.send_to(&self.tx_buf, to);
    }

    fn send_cached_status_response(&mut self, challenge: Option<&str>, to: SocketAddr) {
        self.state.refresh_oob_cache();
        self.tx_buf.clear();
        self.tx_buf.extend_from_slice(&OOB_HEADER);
        self.tx_buf.extend_from_slice(b"statusResponse\n");
        let info_start = self.tx_buf.len();
        self.tx_buf
            .extend_from_slice(self.state.oob_cache.status_info.as_bytes());
        if let Some(ch) = challenge.filter(|c| is_valid_oob_challenge(c)) {
            let suffix_len = 11 + ch.len();
            if self.tx_buf.len() + suffix_len < MAX_PACKETLEN {
                self.tx_buf.extend_from_slice(b"\\challenge\\");
                self.tx_buf.extend_from_slice(ch.as_bytes());
            }
        }
        truncate_oob_infostring(&mut self.tx_buf, info_start, MAX_PACKETLEN - 1);
        self.tx_buf.push(b'\n');
        for line in self.state.oob_cache.status_players.split_inclusive('\n') {
            if self.tx_buf.len() + line.len() > MAX_PACKETLEN {
                break;
            }
            self.tx_buf.extend_from_slice(line.as_bytes());
        }
        let _ = self.transport.send_to(&self.tx_buf, to);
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
                self.send_cached_info_response(challenge.as_deref(), from);
            }
            ServerOobRequest::GetStatus { challenge } => {
                if !self.oob_limiter.allow(from.ip(), now) {
                    return;
                }
                self.send_cached_status_response(challenge.as_deref(), from);
            }
            ServerOobRequest::GetChallenge { .. } => {
                if let Some(challenge) = self.challenges.issue(from, now) {
                    let reply = build_challenge_response(challenge, false);
                    let _ = self.transport.send_to(&reply, from);
                }
            }
            ServerOobRequest::Connect(userinfo) => {
                self.handle_direct_connect(userinfo, from, packet.len(), now);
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

    fn handle_direct_connect(
        &mut self,
        mut userinfo: InfoString,
        from: SocketAddr,
        packet_len: usize,
        now: Instant,
    ) {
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

        // 3. Native-mode compatibility & legacy client gate (#50, #70, plan §3.3):
        //    Require `etgold` userinfo key, `EtGoldCapabilities::NATIVE_PROTOCOL`, and
        //    `config.etgold_min_version`, replying with `print\n[err_dialog]<msg>\n` (NEVER
        //    `[err_update]` or `[err_prot]`).
        if self.state.mode == EtGoldServerMode::Native {
            match parse_userinfo_etgold(&userinfo) {
                None => {
                    let reply = build_oob_error_dialog(&self.state.effective_etgold_message);
                    let _ = self.transport.send_to(&reply, from);
                    tracing::info!(%from, "rejected legacy client on Native server with [err_dialog]");
                    return;
                }
                Some(eg_info) => {
                    if !eg_info
                        .capabilities
                        .contains(EtGoldCapabilities::NATIVE_PROTOCOL)
                    {
                        let reply = build_oob_error_dialog(&self.state.effective_etgold_message);
                        let _ = self.transport.send_to(&reply, from);
                        tracing::info!(
                            %from,
                            version = %eg_info.version,
                            caps = %format!("{:x}", eg_info.capabilities),
                            "rejected ETGold client lacking NATIVE_PROTOCOL on Native server"
                        );
                        return;
                    }
                    if !satisfies_etgold_min(eg_info.version, self.state.config.etgold_min_version)
                    {
                        let min_str = self
                            .state
                            .config
                            .etgold_min_version
                            .map_or_else(String::new, |v| v.to_string());
                        let msg = format!(
                            "{} (requires ETGold >= {min_str}, yours is {})",
                            self.state.effective_etgold_message, eg_info.version
                        );
                        let reply = build_oob_error_dialog(&msg);
                        let _ = self.transport.send_to(&reply, from);
                        tracing::info!(
                            %from,
                            client_ver = %eg_info.version,
                            min_ver = %min_str,
                            "rejected outdated ETGold client on Native server"
                        );
                        return;
                    }
                }
            }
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

        // 5. Passive connect-time fingerprint check & record preparation (#82).
        let mut fp_record_id: Option<String> = None;
        let mut fp_handshake: Option<HandshakeSignal> = None;
        let mut fp_flag_note: Option<String> = None;
        if self.state.fingerprint_enabled {
            let now_epoch = current_unix_epoch_secs();
            let handshake = HandshakeSignal::from_connect(&userinfo, 0, packet_len);
            let network = NetworkSignal::new(from.ip(), None, false);
            let player_name = userinfo
                .get("name")
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .unwrap_or("UnnamedPlayer")
                .to_owned();
            let identity = IdentityHints {
                et_guid: userinfo
                    .get("cl_guid")
                    .map(str::trim)
                    .filter(|g| !g.is_empty())
                    .map(ToOwned::to_owned),
                names: vec![player_name],
                auth_account: None,
            };
            let candidate = PlayerFingerprint {
                network: network.clone(),
                handshake: handshake.clone(),
                clock_skew: None,
                input_signature: None,
                identity: identity.clone(),
                last_seen_epoch_secs: now_epoch,
                ban_expires_epoch_secs: None,
                evidence_clip_id: None,
            };
            if let Some((matched_id, breakdown)) =
                self.fingerprints
                    .find_best_match(&candidate, &self.fingerprint_matcher, now_epoch)
            {
                match breakdown.action {
                    FingerprintAction::AutoKick => {
                        tracing::warn!(
                            %from,
                            matched_id,
                            score = breakdown.total_score,
                            "rejected connect matching banned fingerprint (AutoKick)"
                        );
                        let reply = build_oob_error_dialog("You are banned from this server.");
                        let _ = self.transport.send_to(&reply, from);
                        return;
                    }
                    FingerprintAction::FlagForReview => {
                        tracing::info!(
                            %from,
                            matched_id,
                            score = breakdown.total_score,
                            confidence = ?breakdown.confidence,
                            "connect matched banned fingerprint; flagging for admin review"
                        );
                        fp_flag_note = Some(format!(
                            "fingerprint {:?} match against {matched_id} (score {:.2})",
                            breakdown.confidence, breakdown.total_score
                        ));
                    }
                    FingerprintAction::None => {}
                }
            }
            let ja3_prefix = &handshake.ja3_hash[..handshake.ja3_hash.len().min(16)];
            let record_id = format!("fp:{ja3_prefix}:{}", network.subnet.to_bucket_string());
            let merged = if let Some(existing) = self.fingerprints.get(&record_id).cloned() {
                let mut names = existing.identity.names;
                for name in &identity.names {
                    if !names.iter().any(|n| n == name) && names.len() < 16 {
                        names.push(name.clone());
                    }
                }
                PlayerFingerprint {
                    network,
                    handshake: handshake.clone(),
                    clock_skew: existing.clock_skew,
                    input_signature: existing.input_signature,
                    identity: IdentityHints {
                        et_guid: identity.et_guid.or(existing.identity.et_guid),
                        names,
                        auth_account: identity.auth_account.or(existing.identity.auth_account),
                    },
                    last_seen_epoch_secs: now_epoch,
                    ban_expires_epoch_secs: existing.ban_expires_epoch_secs,
                    evidence_clip_id: existing.evidence_clip_id,
                }
            } else {
                candidate
            };
            self.fingerprints.upsert(record_id.clone(), merged);
            fp_record_id = Some(record_id);
            fp_handshake = Some(handshake);
        }

        // 6. Parse client `qport` and strip/replace server-owned `ip` key (rejecting on overflow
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

        // 7. Reuse an active (non-Free, non-Zombie) slot for same `(addr, qport)` via `O(1)` map,
        //    enforce `sv_maxClientsPerIp`, or allocate a free slot honoring `sv_privateClients`
        //    (#66, #69, #80).
        let max_clients = self.state.effective_max_clients();
        let existing_slot = self
            .state
            .lookup_client_slot(from, qport)
            .filter(|&idx| idx < max_clients);

        if existing_slot.is_none() && self.state.config.sv_max_clients_per_ip > 0 {
            let ip_count = self
                .state
                .clients
                .iter()
                .take(max_clients)
                .filter(|slot| {
                    slot.as_ref().is_some_and(|c| {
                        !c.is_bot
                            && c.addr.ip() == from.ip()
                            && ServerState::is_live_client_state(c.state)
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
                self.territory_last_input.remove(&idx);
                self.territory_intermission_ready.remove(&idx);
                self.suspicion.remove_client(idx as i32);
                self.admin_review.remove_client(idx as i32);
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
                let slot_or_yielded = if found.is_some() {
                    found
                } else {
                    let preferred_team = {
                        let (ax, al) = self.bot_runtime.manager.team_counts();
                        if ax >= al {
                            Some(BotTeam::Axis)
                        } else {
                            Some(BotTeam::Allies)
                        }
                    };
                    let candidate = self
                        .bot_runtime
                        .manager
                        .pick_yield_candidate(preferred_team)
                        .filter(|&idx| {
                            idx >= start_slot
                                && idx < max_clients
                                && self.state.clients[idx].as_ref().is_some_and(|c| c.is_bot)
                        })
                        .or_else(|| {
                            self.state
                                .clients
                                .iter()
                                .enumerate()
                                .take(max_clients)
                                .skip(start_slot)
                                .rev()
                                .find_map(|(idx, slot)| {
                                    slot.as_ref().is_some_and(|c| c.is_bot).then_some(idx)
                                })
                        });
                    if let Some(bot_slot) = candidate {
                        let _ = self.drop_client_slot(bot_slot, "Made room for human player", now);
                        Some(bot_slot)
                    } else {
                        None
                    }
                };
                match slot_or_yielded {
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
        client.update_profile_for_mode(self.state.mode);
        client
            .timing_guard
            .reset_for_active(self.state.level_time_ms);
        client.update_rate_from_userinfo(self.state.config.sv_max_rate);
        client.pure_verified = !self.state.config.sv_pure;
        client.fingerprint_id = fp_record_id;
        client.handshake_signal = fp_handshake;
        let client_name = client.name().to_owned();
        self.state.set_client_slot(slot_idx, client);

        // Ask the game module whether this client may join (`GAME_CLIENT_CONNECT`).
        match self.hosts.active_mut().client_connect(
            slot_idx as i32,
            existing_slot.is_none(),
            false,
            &mut self.state,
        ) {
            Ok(None) => {
                if let Some(note) = fp_flag_note {
                    let clip = self.demo_buffer.capture_clip(
                        slot_idx as i32,
                        self.state.world.map_name.clone(),
                        note.clone(),
                        DEFAULT_EVIDENCE_CLIP_WINDOW_MS,
                    );
                    let _ = self.admin_review.record_flag_with_clip(
                        slot_idx as i32,
                        client_name,
                        self.suspicion.score(slot_idx as i32),
                        note,
                        clip,
                    );
                }
                let _ = self.transport.send_to(&build_connect_response(), from);
                self.bot_runtime.quota_dirty = true;
                tracing::info!(client_num = slot_idx, %from, "client connected");
            }
            Ok(Some(reject_reason)) => {
                self.state.remove_client_slot(slot_idx);
                let reply = build_oob_error_dialog(&reject_reason);
                let _ = self.transport.send_to(&reply, from);
            }
            Err(err) => {
                self.state.remove_client_slot(slot_idx);
                tracing::error!(%err, "GAME_CLIENT_CONNECT failed");
            }
        }
    }

    fn handle_client_packet(&mut self, datagram: &[u8], from: SocketAddr, now: Instant) {
        if datagram.len() < 6 {
            return;
        }
        let qport = u16::from_le_bytes([datagram[4], datagram[5]]);
        let Some(slot_idx) = self.state.lookup_client_slot(from, qport) else {
            return;
        };

        self.reassembled_buf.clear();
        let (challenge, profile, gamestate_already_sent) = {
            let Some(client) = self.state.clients[slot_idx].as_mut() else {
                return;
            };
            client.last_packet_at = now;
            match client
                .netchan
                .process_into(datagram, &mut self.reassembled_buf)
            {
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
            parse_client_message_into(
                &mut self.reassembled_buf,
                challenge,
                self.state.checksum_feed,
                profile,
                |seq| client.server_command_bytes(seq),
                &mut self.client_msg_scratch,
            )
        };
        if let Err(err) = parsed {
            tracing::debug!(
                client_num = slot_idx,
                %from,
                %err,
                "ignored invalid client message"
            );
            return;
        }

        self.client_new_commands_scratch.clear();
        let server_id = self.client_msg_scratch.server_id;
        let (command_jump_too_large, ping_update) = {
            let Some(client) = self.state.clients[slot_idx].as_mut() else {
                return;
            };
            if !client.update_reliable_acknowledge(self.client_msg_scratch.reliable_acknowledge) {
                tracing::debug!(
                    client_num = slot_idx,
                    %from,
                    ack = self.client_msg_scratch.reliable_acknowledge,
                    seq = client.reliable_sequence,
                    "ignored client packet with out-of-range reliable_acknowledge"
                );
                return;
            }
            let ping_update =
                client.update_ping_from_ack(self.client_msg_scratch.message_acknowledge, now);
            client.force_no_delta = self.client_msg_scratch.explicit_no_delta;
            if self.client_msg_scratch.explicit_no_delta {
                client.delta_message = -1;
            } else if self.client_msg_scratch.delta_move {
                client.delta_message = self.client_msg_scratch.message_acknowledge;
            }
            client.last_server_id = server_id;

            let mut jump_too_large = false;
            let mut raw_iter = self.client_msg_scratch.reliable_command_bytes.drain(..);
            for (seq, cmd) in self.client_msg_scratch.reliable_commands.drain(..) {
                let raw = raw_iter
                    .next()
                    .map(|(_, bytes)| bytes)
                    .unwrap_or_else(|| cmd.as_bytes().to_vec());
                if client.is_client_command_jump_too_large(seq) {
                    jump_too_large = true;
                    break;
                }
                if client.record_client_command(seq, raw) {
                    self.client_new_commands_scratch.push(cmd);
                }
            }
            (jump_too_large, ping_update)
        };

        if let Some(ping_ms) = ping_update {
            self.hosts
                .active_mut()
                .set_client_ping(slot_idx as i32, ping_ms);
            self.state.invalidate_oob_cache();
        }

        if command_jump_too_large {
            self.drop_client_slot(slot_idx, "Client command overflow", now);
            return;
        }

        let stale_server_id = server_id != self.state.server_id;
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

        if !self.client_new_commands_scratch.is_empty() {
            let mut new_commands = std::mem::take(&mut self.client_new_commands_scratch);
            for cmd in &new_commands {
                if !self.is_client_slot_live_and_undropped(slot_idx) {
                    break;
                }
                self.execute_client_command(slot_idx, cmd, stale_server_id, now);
            }
            new_commands.clear();
            self.client_new_commands_scratch = new_commands;
        }

        // Skip stale-map `usercmds` and stop processing if client disconnected / was dropped (#66).
        if stale_server_id || !self.is_client_slot_live_and_undropped(slot_idx) {
            return;
        }

        // Feed incoming usercmds into the game host (`GAME_CLIENT_THINK`).
        if !self.client_msg_scratch.usercmds.is_empty() {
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
                    client
                        .timing_guard
                        .reset_for_active(self.state.level_time_ms);
                    enter_game = true;
                }
                if enter_game {
                    self.seed_initial_territory_sync_for_client(slot_idx);
                    let _ = self
                        .hosts
                        .active_mut()
                        .client_begin(slot_idx as i32, &mut self.state);
                    if self.state.fingerprint_enabled {
                        self.state.send_server_command(
                            slot_idx as i32,
                            &format!("print \"^3Privacy: {PRIVACY_DISCLOSURE_NOTICE}\\n\""),
                        );
                    }
                }
                // ET:Legacy `SV_UserMove`: skip cmds newer than the packet's last one (from
                // before a map_restart) and cmds already executed (the `cl_packetdup` resends,
                // and the `serverTime 0` cmds a client sends before its first snapshot).
                let newest_time = self
                    .client_msg_scratch
                    .usercmds
                    .last()
                    .map_or(0, |c| c.server_time);
                let usercmd_count = self.client_msg_scratch.usercmds.len();
                let mut packet_cmd_elapsed_ms: i32 = 0;
                for cmd_idx in 0..usercmd_count {
                    let mut cmd = self.client_msg_scratch.usercmds[cmd_idx];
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
                    let level_time_ms = self.state.level_time_ms;
                    let is_native = self.state.mode == EtGoldServerMode::Native;
                    let verdict = self.state.clients[slot_idx].as_mut().map(|c| {
                        if is_native {
                            c.timing_guard.validate_usercmd(&cmd, level_time_ms)
                        } else {
                            c.timing_guard.validate_usercmd_classic(&cmd, level_time_ms)
                        }
                    });
                    match verdict {
                        Some(CommandTimingVerdict::Accept {
                            effective_server_time,
                            ..
                        }) => {
                            if is_native {
                                cmd.server_time = effective_server_time;
                            }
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

                    if last_time > 0 {
                        let cmd_dt = raw_time.wrapping_sub(last_time);
                        if (1..=200).contains(&cmd_dt) {
                            packet_cmd_elapsed_ms = packet_cmd_elapsed_ms.saturating_add(cmd_dt);
                        }
                    }

                    if let Some(client) = self.state.clients[slot_idx].as_mut() {
                        client.last_usercmd = cmd;
                        client.last_raw_usercmd_time = raw_time;
                        if self.state.fingerprint_enabled {
                            client.input_signature.record_usercmd(
                                raw_time,
                                cmd.angles[0],
                                cmd.angles[1],
                            );
                        }
                    }
                    let has_action_input = cmd.forward_move != 0
                        || cmd.right_move != 0
                        || cmd.up_move != 0
                        || cmd.buttons != 0
                        || cmd.wbuttons != 0;
                    let angles_changed = self
                        .territory_last_input
                        .get(&slot_idx)
                        .is_none_or(|&(_, prev_angles)| prev_angles != cmd.angles);
                    if has_action_input || angles_changed {
                        self.territory_last_input
                            .insert(slot_idx, (level_time_ms, cmd.angles));
                    }

                    let view_angles = Vec3::new(
                        short2angle(cmd.angles[0] as i16),
                        short2angle(cmd.angles[1] as i16),
                        short2angle(cmd.angles[2] as i16),
                    );
                    self.suspicion.record_view_angles(
                        slot_idx as i32,
                        self.state.level_time_ms,
                        view_angles,
                    );

                    let _ = self
                        .hosts
                        .active_mut()
                        .client_think(slot_idx as i32, &mut self.state);
                }
                self.drain_and_evaluate_combat_events();

                // Feed wall-clock arrival cadence into ClockSkewEstimator once per move packet
                // (never invoking `.estimate()` on the hot packet path, #82).
                if self.state.fingerprint_enabled
                    && packet_cmd_elapsed_ms > 0
                    && let Some(client) = self.state.clients[slot_idx].as_mut()
                {
                    let arrival_us = now
                        .saturating_duration_since(self.state.started_at)
                        .as_micros()
                        .min(i64::MAX as u128) as i64;
                    client.clock_skew.record_packet_arrival(
                        arrival_us,
                        i64::from(packet_cmd_elapsed_ms).saturating_mul(1000),
                    );
                }
            }
        }
    }

    fn send_gamestate_to_client(&mut self, slot_idx: usize, now: Instant) {
        let Some(client) = self.state.clients[slot_idx].as_mut() else {
            return;
        };
        if client.is_bot {
            return;
        }
        let outgoing_seq = client.netchan.outgoing_sequence;
        let gs = self.state.world.build_gamestate(
            slot_idx as i32,
            client.reliable_sequence,
            self.state.checksum_feed,
        );
        match client.build_paced_outbound_datagram_into(
            &mut self.msg_writer,
            Some(&gs),
            None,
            None,
            &self.state.flat_baselines,
            now,
            &mut self.tx_buf,
        ) {
            Ok(()) => {
                client.mark_gamestate_sent(outgoing_seq, now);
                let addr = client.addr;
                let _ = self.transport.send_to(&self.tx_buf, addr);
            }
            Err(err) => {
                tracing::warn!(client_num = slot_idx, %err, "failed to build gamestate datagram");
            }
        }
    }

    /// Sends the `donedl` gamestates deferred by [`Self::execute_client_command`] once the
    /// client's staged fragments have drained and the resend interval has passed. Runs before any
    /// datagram of this frame is batched, so the gamestate keeps its Netchan order.
    fn send_requested_gamestates(&mut self, now: Instant) {
        for slot_idx in 0..self.state.clients.len() {
            let Some(client) = self.state.clients[slot_idx].as_mut() else {
                continue;
            };
            if client.is_bot
                || !client.gamestate_requested
                || !ServerState::is_live_client_state(client.state)
                || client.has_unsent_fragments()
                || !client.can_resend_gamestate(now, GAMESTATE_RESEND_INTERVAL)
            {
                continue;
            }
            // Answered (or failed to build) once; a failure must not retry every frame.
            client.gamestate_requested = false;
            self.send_gamestate_to_client(slot_idx, now);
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
                // `SV_DoneDownload_f` always answers with a gamestate, and the client asks only
                // once. Behind staged fragments (or within the resend interval) defer it to
                // `send_requested_gamestates` instead of dropping it, which left the client on
                // the download screen forever.
                let send_now = self.state.clients[slot_idx].as_ref().is_some_and(|c| {
                    !c.has_unsent_fragments()
                        && (had_download || c.can_resend_gamestate(now, GAMESTATE_RESEND_INTERVAL))
                });
                if send_now {
                    self.send_gamestate_to_client(slot_idx, now);
                } else if let Some(client) = self.state.clients[slot_idx].as_mut() {
                    client.gamestate_requested = true;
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
            self.state.invalidate_oob_cache();
            if should_notify {
                let _ = self
                    .hosts
                    .active_mut()
                    .client_userinfo_changed(slot_idx as i32, &mut self.state);
            }
            return;
        }

        if cmd.eq_ignore_ascii_case("report") {
            let throttled = self.state.clients[slot_idx].as_mut().is_some_and(|client| {
                let too_fast = client
                    .last_report_at
                    .is_some_and(|prev| now.saturating_duration_since(prev) < REPORT_MIN_INTERVAL);
                if !too_fast {
                    client.last_report_at = Some(now);
                }
                too_fast
            });
            if throttled {
                self.state.send_server_command(
                    slot_idx as i32,
                    "cpm \"Please wait before submitting another report.\"",
                );
                return;
            }
            if args.argc() < 2 {
                self.state.send_server_command(
                    slot_idx as i32,
                    "cpm \"Usage: report <slot|name> [reason]\"",
                );
                return;
            }
            let Some((target_slot, target_name)) = self.resolve_live_client_target(args.argv(1))
            else {
                self.state
                    .send_server_command(slot_idx as i32, "cpm \"Player not found.\"");
                return;
            };
            if target_slot == slot_idx {
                self.state
                    .send_server_command(slot_idx as i32, "cpm \"You cannot report yourself.\"");
                return;
            }
            let reason = if args.argc() >= 3 {
                args.args_from(2)
            } else {
                "player report".to_owned()
            };
            let safe_reason = reason.replace('"', "'");
            let clip = self.demo_buffer.capture_clip(
                target_slot as i32,
                self.state.world.map_name.clone(),
                format!("reported by slot {slot_idx}: {safe_reason}"),
                DEFAULT_EVIDENCE_CLIP_WINDOW_MS,
            );
            let clip_id = self.admin_review.record_flag_with_clip(
                target_slot as i32,
                target_name.clone(),
                self.suspicion.score(target_slot as i32),
                format!("report(slot {slot_idx}): {safe_reason}"),
                clip,
            );
            self.state.send_server_command(
                slot_idx as i32,
                &format!("cpm \"Report filed for {target_name} (clip #{clip_id}).\""),
            );
            return;
        }

        if (cmd.eq_ignore_ascii_case("callvote") || cmd.eq_ignore_ascii_case("cv"))
            && args.argc() >= 2
            && (args.argv(1).eq_ignore_ascii_case("kick")
                || args.argv(1).eq_ignore_ascii_case("clientkick"))
        {
            if args.argc() < 3 {
                self.state.send_server_command(
                    slot_idx as i32,
                    "cpm \"Usage: callvote kick <slot|name>\"",
                );
                return;
            }
            let Some((target_slot, target_name)) = self.resolve_live_client_target(args.argv(2))
            else {
                self.state
                    .send_server_command(slot_idx as i32, "cpm \"Player not found.\"");
                return;
            };
            let target_suspicion = self.suspicion.score(target_slot as i32);
            let active_players = self.state.active_client_count();
            let _ = self.callvote.start_kick_vote(
                slot_idx as i32,
                target_slot as i32,
                &target_name,
                target_suspicion,
                None,
                active_players,
                self.state.level_time_ms,
                &mut self.state,
            );
            return;
        }

        if cmd.eq_ignore_ascii_case("vote") && self.callvote.is_active() {
            self.state.cmd_args = args;
            let active_players = self.state.active_client_count();
            let _ = self.callvote.handle_client_command(
                slot_idx as i32,
                active_players,
                self.state.level_time_ms,
                &mut self.state,
            );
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

        if self.territory_engine.is_some() {
            if self.territory_intermission && cmd.eq_ignore_ascii_case("imready") {
                self.territory_intermission_ready.insert(slot_idx);
                self.maybe_accelerate_territory_intermission_restart();
                return;
            }
            if cmd.eq_ignore_ascii_case("setspawnpt") || cmd.eq_ignore_ascii_case("spawnpt") {
                self.handle_territory_setspawnpt(slot_idx, &args);
                return;
            }
            if cmd.eq_ignore_ascii_case("rally") {
                self.handle_territory_rally(slot_idx);
                return;
            }
            if cmd.eq_ignore_ascii_case("construct_spawn") {
                self.handle_territory_construct_spawn(slot_idx);
                return;
            }
            if cmd.eq_ignore_ascii_case("sabotage") {
                self.handle_territory_sabotage(slot_idx);
                return;
            }
            if cmd.eq_ignore_ascii_case("fireteam") {
                self.handle_territory_fireteam(slot_idx, &args);
                return;
            }
            if cmd.eq_ignore_ascii_case("resupply") {
                self.sync_territory_clients_state();
                if let Some(sync) = self.state.territory_client_sync.get(&(slot_idx as i32))
                    && !sync.supplied
                {
                    self.state.send_server_command(
                        slot_idx as i32,
                        "cpm \"Resupply disabled: region is cut off from HQ!\"",
                    );
                    return;
                }
            }
        }

        let is_bot_sender = self
            .state
            .clients
            .get(slot_idx)
            .and_then(Option::as_ref)
            .is_some_and(|c| c.is_bot);
        if !is_bot_sender
            && (cmd.eq_ignore_ascii_case("vsay_team") || cmd.eq_ignore_ascii_case("say_team"))
            && args.argc() >= 2
            && self.bot_runtime.manager.bot_count() > 0
        {
            let ps = self.hosts.active().client_player_state(slot_idx as i32);
            let sender_team = BotTeam::from_et_team(i32::from(ps.persistant[PERS_TEAM]));
            if matches!(sender_team, BotTeam::Axis | BotTeam::Allies) {
                let text = args.args_from(1);
                self.bot_runtime.on_human_team_message(
                    cmd.eq_ignore_ascii_case("vsay_team"),
                    slot_idx,
                    sender_team,
                    ps.origin,
                    &text,
                    self.state.level_time_ms,
                    self.territory_engine.as_ref(),
                );
            }
        }

        let is_team_cmd = cmd.eq_ignore_ascii_case("team");

        // Forward game-level client command to `GAME_CLIENT_COMMAND`.
        self.state.cmd_args = args;
        let _ = self
            .hosts
            .active_mut()
            .client_command(slot_idx as i32, &mut self.state);

        if is_team_cmd && self.territory_engine.is_some() {
            self.on_territory_client_team_changed(slot_idx);
        }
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
        self.callvote.reset(&mut self.state);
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

        // Discover and publish active data-driven vehicle definitions from VFS for Native maps
        // before `GAME_INIT` so `NativeVehicleGameHost` and clients receive identical IDs, paths,
        // hashes, and `sv_pure` referenced paks (#168).
        if self.state.mode == EtGoldServerMode::Native {
            let loaded_defs = LoadedVehicleDefs::load_from_vfs(&self.state.vfs);
            let mut cs_updates = Vec::new();
            {
                let vehicle_ent_str = self
                    .territory_manifest
                    .as_ref()
                    .map(|m| m.entity_string.as_str())
                    .unwrap_or_else(|| self.state.world.collision().entity_string());
                loaded_defs.publish_configstrings(vehicle_ent_str, |idx, val| {
                    cs_updates.push((idx, val.to_owned()));
                });
            }
            for (idx, val) in cs_updates {
                self.state.world.set_configstring(idx, &val);
            }
            self.state.vehicle_defs = loaded_defs;
        } else {
            self.state.vehicle_defs = LoadedVehicleDefs::with_builtins();
        }

        self.state.info_broadcast_coalescer.begin_batch();
        let init_res = self.hosts.active_mut().init(
            self.state.level_time_ms,
            self.state.checksum_feed,
            true,
            &mut self.state,
        );
        let pending_info = self.state.info_broadcast_coalescer.end_batch();
        if !pending_info.is_empty() {
            self.state.flush_info_configstrings(pending_info);
        }
        init_res?;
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
        self.state.rebuild_flat_baselines();
        self.territory_last_input.clear();
        self.territory_selected_spawns.clear();
        self.territory_intermission = false;
        self.territory_match_started = false;
        self.territory_intermission_ready.clear();
        self.state.clear_territory_client_syncs();
        self.state.pending_territory_host_events.clear();
        self.world_bounds.reset();
        if let Some(manifest) = self.territory_manifest.clone() {
            let map_name = self.state.world.map_name.clone();
            self.territory_engine = None;
            self.init_territory_engine_if_applicable(Some(&manifest), &map_name);
        }
        self.bot_runtime.on_map_restart();

        self.state.send_server_command(-1, "map_restart");

        let settled_time_ms = self.state.level_time_ms;
        let mut reattach = Vec::new();
        for (slot_idx, slot) in self.state.clients.iter_mut().enumerate() {
            if let Some(client) = slot.as_mut()
                && ServerState::is_live_client_state(client.state)
            {
                let was_active = client.state == ClientSlotState::Active;
                let is_bot = client.is_bot;
                client.delta_message = -1;
                client.force_no_delta = true;
                client.last_raw_usercmd_time = 0;
                client.timing_guard.reset_for_active(settled_time_ms);
                client.interest_state.clear();
                client.routed_sounds.clear();
                reattach.push((slot_idx, was_active, is_bot));
            }
        }

        for (slot_idx, was_active, is_bot) in reattach {
            match self.hosts.active_mut().client_connect(
                slot_idx as i32,
                false,
                is_bot,
                &mut self.state,
            ) {
                Ok(None) => {
                    if was_active || is_bot {
                        self.seed_initial_territory_sync_for_client(slot_idx);
                        let _ = self
                            .hosts
                            .active_mut()
                            .client_begin(slot_idx as i32, &mut self.state);
                        if is_bot {
                            self.sync_bot_team_and_class(slot_idx, now);
                        }
                    }
                }
                Ok(Some(reason)) => {
                    let _ = self.drop_client_slot(slot_idx, &reason, now);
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
            if client.is_bot {
                continue;
            }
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

    fn record_demo_frame(&mut self, snapshot_entries: &[SnapshotEntityEntry]) {
        if !self.demo_buffer.is_enabled() || self.state.active_client_count() == 0 {
            return;
        }
        self.demo_players_scratch.clear();
        for client in self.state.clients.iter().flatten() {
            if client.state == ClientSlotState::Active {
                self.demo_players_scratch.push(
                    self.hosts
                        .active()
                        .client_player_state(client.client_num as i32),
                );
            }
        }
        self.demo_buffer.record_snapshot_iter(
            self.state.level_time_ms,
            self.demo_players_scratch.iter(),
            snapshot_entries.iter().map(|entry| &entry.entity),
        );
    }

    #[cfg(test)]
    fn send_client_messages(&mut self, now: Instant) {
        let has_snapshot_clients = self.state.clients.iter().flatten().any(|c| {
            !c.is_bot
                && matches!(c.state, ClientSlotState::Primed | ClientSlotState::Active)
                && !c.has_unsent_fragments()
        });
        let snapshot_entries = if has_snapshot_clients {
            self.hosts.active().snapshot_entities_with_meta()
        } else {
            Vec::new()
        };
        self.send_client_messages_with_entries(now, &snapshot_entries);
    }

    fn send_client_messages_with_entries(
        &mut self,
        now: Instant,
        snapshot_entries: &[SnapshotEntityEntry],
    ) {
        // 0. Deferred `donedl` gamestates whose fragments drained last frame.
        self.send_requested_gamestates(now);

        // 1. Drain staged paced Netchan fragments first per client rate budget (#66, #80).
        let client_slots = self.state.clients.len();
        for slot_idx in 0..client_slots {
            let needs_poll = self.state.clients[slot_idx].as_ref().is_some_and(|c| {
                !c.is_bot && ServerState::is_live_client_state(c.state) && c.has_unsent_fragments()
            });
            if !needs_poll {
                continue;
            }
            let mut tx_dgram = self.pop_tx_buf();
            let sent_addr = self.state.clients[slot_idx].as_mut().and_then(|client| {
                client
                    .poll_next_fragment_into(now, &mut tx_dgram)
                    .then_some(client.addr)
            });
            if let Some(addr) = sent_addr {
                self.tx_batch.push((tx_dgram, addr));
                if self.tx_batch.len() >= MAX_BATCH_SIZE {
                    self.flush_tx_batch();
                }
            } else {
                self.recycle_tx_buf(tx_dgram);
            }
        }

        // 2. Poll active `.pk3` downloads and gather snapshot-eligible clients (#65).
        struct ReadyClient {
            slot_idx: usize,
            client_state: ClientSlotState,
            profile: ProtocolProfile,
            outgoing_seq: i32,
            reliable_seq: i32,
            dl_msg: Option<DownloadMessage>,
            ps: Option<PlayerState>,
        }

        let mut ready_clients: Vec<ReadyClient> = Vec::with_capacity(client_slots);
        let mut snap_ready_indices: Vec<usize> = Vec::new();
        for slot_idx in 0..client_slots {
            let Some((client_state, profile, outgoing_seq, reliable_seq, dl_msg, streaming)) =
                self.state.clients[slot_idx].as_mut().and_then(|client| {
                    // A deferred gamestate goes first: starting another (possibly fragmented)
                    // message would keep `unsent_fragments` set and starve it.
                    if client.is_bot
                        || !matches!(
                            client.state,
                            ClientSlotState::Primed | ClientSlotState::Active
                        )
                        || client.has_unsent_fragments()
                        || client.gamestate_requested
                    {
                        return None;
                    }
                    if client
                        .download
                        .as_ref()
                        .is_some_and(ClientDownload::is_udp_complete)
                    {
                        client.download = None;
                    }
                    // UDP blocks are streamed by `pump_udp_downloads` (step 5); only one-shot
                    // redirect / error messages go out here. A client receiving UDP blocks gets
                    // no snapshots (`SV_SendClientMessages`).
                    let streaming = client
                        .download
                        .as_ref()
                        .is_some_and(ClientDownload::is_udp_streaming);
                    let dl_msg = if streaming {
                        None
                    } else {
                        client
                            .download
                            .as_mut()
                            .and_then(|dl| dl.next_message_at(now))
                    };
                    Some((
                        client.state,
                        client.profile,
                        client.netchan.outgoing_sequence,
                        client.reliable_sequence,
                        dl_msg,
                        streaming,
                    ))
                })
            else {
                continue;
            };

            let ps = if dl_msg.is_none() && !streaming {
                let ps = self.hosts.active().client_player_state(slot_idx as i32);
                if let Some(client) = self.state.clients[slot_idx].as_mut() {
                    // `PERS_SCORE = 0` in `persEnum_t` (#69).
                    client.score = i32::from(ps.persistant[0]);
                }
                snap_ready_indices.push(ready_clients.len());
                Some(ps)
            } else {
                None
            };

            ready_clients.push(ReadyClient {
                slot_idx,
                client_state,
                profile,
                outgoing_seq,
                reliable_seq,
                dl_msg,
                ps,
            });
        }

        // 3. Emit snapshots for BOTH `Active` and `Primed` clients when no download block is
        //    being streamed (`SNAPFLAG_NOT_ACTIVE` for `Primed`):
        //    - Native mode runs `InterestEngine` (spatial CSR grid, LOS enemy occlusion, dynamic
        //      MTU byte packing, Protocol 84 carry-forward, and coarse sound routing, #71, #76).
        //    - Classic mode preserves exact `SVF_*` / bmodel AABB PVS / `snapshot_callback_ext` /
        //      `MAX_SNAPSHOT_ENTITIES` (256) parity (#64, #69).
        let mut snapshots: Vec<Option<Snapshot>> = (0..ready_clients.len()).map(|_| None).collect();

        if !snap_ready_indices.is_empty() {
            let tracked = if self.state.mode == EtGoldServerMode::Native {
                self.hosts.active().tracked_entities()
            } else {
                Vec::new()
            };
            let use_interest_engine = self.state.mode == EtGoldServerMode::Native
                && (!tracked.is_empty() || snapshot_entries.is_empty());

            if use_interest_engine {
                let sound_events = self.hosts.active().last_sound_events();
                self.interest_engine.rebuild_grid(&tracked);

                let mut observer_views = Vec::with_capacity(snap_ready_indices.len());
                let mut observer_states = Vec::with_capacity(snap_ready_indices.len());
                let mut assembled_list = Vec::with_capacity(snap_ready_indices.len());
                let mut valid_indices = Vec::with_capacity(snap_ready_indices.len());
                for &rc_idx in &snap_ready_indices {
                    let rc = &ready_clients[rc_idx];
                    let Some(ps) = rc.ps.as_ref() else {
                        continue;
                    };
                    let eye_origin = ps.origin + Vec3::new(0.0, 0.0, ps.viewheight as f32);
                    let view_distance = self
                        .state
                        .config
                        .effective_view_distance(DEFAULT_NATIVE_VIEW_DISTANCE);
                    observer_views.push(ObserverView {
                        client_num: ps.client_num,
                        eye_origin,
                        velocity: ps.velocity,
                        team: team_from_player_state(ps),
                        view_distance,
                        byte_budget: DEFAULT_MTU_PAYLOAD_LIMIT
                            .saturating_sub(DEFAULT_MTU_TRAILER_RESERVE),
                    });
                    let (interest_state, recycled_ents) =
                        self.state.clients[rc.slot_idx].as_mut().map_or_else(
                            || (ClientInterestState::new(), Vec::new()),
                            |c| {
                                let state = std::mem::take(&mut c.interest_state);
                                let (ents, _) = c.take_reusable_snapshot_buffers();
                                (state, ents)
                            },
                        );
                    observer_states.push(interest_state);
                    assembled_list.push(AssembledSnapshotEntities {
                        entities: recycled_ents,
                        ..AssembledSnapshotEntities::default()
                    });
                    valid_indices.push(rc_idx);
                }

                {
                    let baselines_map = self.state.world.baselines();
                    let budgets: Vec<DynamicMtuBudget<'_>> = valid_indices
                        .iter()
                        .map(|&rc_idx| {
                            let rc = &ready_clients[rc_idx];
                            let old_snap = self.state.clients[rc.slot_idx]
                                .as_ref()
                                .and_then(ServerClient::delta_reference_snapshot);
                            let max_entities = if matches!(
                                rc.profile,
                                ProtocolProfile::Et260b | ProtocolProfile::EtLegacy
                            ) {
                                MAX_SNAPSHOT_ENTITIES
                            } else {
                                usize::MAX
                            };
                            DynamicMtuBudget {
                                old_snap,
                                baselines: baselines_map,
                                profile: rc.profile,
                                remaining_bytes: DEFAULT_MTU_PAYLOAD_LIMIT
                                    .saturating_sub(DEFAULT_MTU_TRAILER_RESERVE)
                                    .saturating_sub(128),
                                max_entities,
                            }
                        })
                        .collect();
                    self.interest_engine.evaluate_batch_with_mtu_into(
                        self.state.world.collision(),
                        &tracked,
                        &observer_views,
                        &budgets,
                        &mut observer_states,
                        &mut assembled_list,
                    );
                }

                for ((rc_idx, assembled), state) in valid_indices
                    .into_iter()
                    .zip(assembled_list)
                    .zip(observer_states)
                {
                    let rc = &mut ready_clients[rc_idx];
                    self.suspicion.update_visible_enemies(
                        rc.slot_idx as i32,
                        &assembled.visible_enemies,
                        self.state.level_time_ms,
                    );
                    if let Some(client) = self.state.clients[rc.slot_idx].as_mut() {
                        client.interest_state = state;
                        client.routed_sounds.clear();
                        for ev in &sound_events {
                            client.routed_sounds.push(
                                assembled.route_sound_origin(ev.vehicle_entity_num, ev.origin),
                            );
                        }
                    }

                    let Some(ps) = rc.ps.take() else {
                        continue;
                    };
                    let area_mask = {
                        let world = self.state.world.collision();
                        let leaf = world.point_leafnum(ps.origin);
                        let area = world.leaf_area(leaf);
                        InlineAreaMask::from_writer(|buf| world.write_area_bits(area, buf).max(1))
                    };

                    let mut snap_flags = self.state.snap_flag_server_bit;
                    if rc.client_state == ClientSlotState::Primed {
                        snap_flags |= SNAPFLAG_NOT_ACTIVE;
                    }
                    snapshots[rc_idx] = Some(Snapshot {
                        server_time: self.state.level_time_ms,
                        message_num: rc.outgoing_seq,
                        delta_num: -1,
                        snap_flags,
                        area_mask,
                        player_state: ps,
                        entities: assembled.entities,
                        server_command_num: rc.reliable_seq,
                        valid: true,
                    });
                }
            } else {
                let mut player_teams = [EntityTeam::Neutral; NATIVE_MAX_CLIENTS];
                for slot_idx in 0..client_slots.min(NATIVE_MAX_CLIENTS) {
                    if self.state.clients[slot_idx]
                        .as_ref()
                        .is_some_and(|c| c.state == ClientSlotState::Active)
                    {
                        let other_ps = self.hosts.active().client_player_state(slot_idx as i32);
                        player_teams[slot_idx] = team_from_player_state(&other_ps);
                    }
                }

                for &rc_idx in &snap_ready_indices {
                    let rc = &mut ready_clients[rc_idx];
                    let Some(ps) = rc.ps.take() else {
                        continue;
                    };
                    let view_client_num = ps.client_num;
                    let obs_team = team_from_player_state(&ps);
                    let (mut visible_entities, _) =
                        self.state.clients[rc.slot_idx].as_mut().map_or_else(
                            || (Vec::new(), InlineAreaMask::new()),
                            ServerClient::take_reusable_snapshot_buffers,
                        );
                    let (view_cluster, view_area, area_mask) = {
                        let world = self.state.world.collision();
                        let leaf = world.point_leafnum(ps.origin);
                        let cluster = world.leaf_cluster(leaf);
                        let area = world.leaf_area(leaf);
                        let area_mask = InlineAreaMask::from_writer(|buf| {
                            world.write_area_bits(area, buf).max(1)
                        });
                        (cluster, area, area_mask)
                    };

                    let classic_cap = matches!(
                        rc.profile,
                        ProtocolProfile::Et260b | ProtocolProfile::EtLegacy
                    );
                    let max_snap_entities = if classic_cap {
                        MAX_SNAPSHOT_ENTITIES
                    } else {
                        usize::MAX
                    };
                    let desired_cap = snapshot_entries.len().min(MAX_SNAPSHOT_ENTITIES);
                    if visible_entities.capacity() < desired_cap {
                        visible_entities.reserve(desired_cap - visible_entities.len());
                    }
                    self.visible_enemies_scratch.clear();
                    for entry in snapshot_entries {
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
                                rc.slot_idx as i32,
                                &mut self.state,
                            )
                        {
                            continue;
                        }
                        if let Ok(ent_slot) = usize::try_from(entry.entity.number)
                            && ent_slot < NATIVE_MAX_CLIENTS
                            && obs_team.is_enemy_of(player_teams[ent_slot])
                        {
                            self.visible_enemies_scratch.push(entry.entity.number);
                        }
                        visible_entities.push(entry.entity);
                        if visible_entities.len() >= max_snap_entities {
                            break;
                        }
                    }

                    self.suspicion.update_visible_enemies(
                        rc.slot_idx as i32,
                        &self.visible_enemies_scratch,
                        self.state.level_time_ms,
                    );

                    let mut snap_flags = self.state.snap_flag_server_bit;
                    if rc.client_state == ClientSlotState::Primed {
                        snap_flags |= SNAPFLAG_NOT_ACTIVE;
                    }
                    snapshots[rc_idx] = Some(Snapshot {
                        server_time: self.state.level_time_ms,
                        message_num: rc.outgoing_seq,
                        delta_num: -1,
                        snap_flags,
                        area_mask,
                        player_state: ps,
                        entities: visible_entities,
                        server_command_num: rc.reliable_seq,
                        valid: true,
                    });
                }
            }
        }

        // 4. Encode outbound messages reusing `self.msg_writer` and `self.state.flat_baselines`,
        //    sending datagrams via batched `UdpTransport::send_batch` (#78, #80).
        for (rc, snap) in ready_clients.into_iter().zip(snapshots) {
            let slot_idx = rc.slot_idx;
            let should_send = self.state.clients[slot_idx].as_ref().is_some_and(|client| {
                matches!(
                    client.state,
                    ClientSlotState::Primed | ClientSlotState::Active
                ) && (rc.dl_msg.is_some()
                    || snap.is_some()
                    || client.reliable_sent != client.reliable_sequence)
            });
            if !should_send {
                continue;
            }

            let mut tx_dgram = self.pop_tx_buf();
            let send_outcome = self.state.clients[slot_idx].as_mut().map(|client| {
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
                let res = client.build_paced_outbound_datagram_into(
                    &mut self.msg_writer,
                    None,
                    rc.dl_msg.as_ref(),
                    snap,
                    &self.state.flat_baselines,
                    now,
                    &mut tx_dgram,
                );
                let has_more_fragments = client.has_unsent_fragments();
                (res, addr, debug_info, has_more_fragments)
            });

            match send_outcome {
                Some((Ok(()), addr, debug_info, has_more_fragments)) => {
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
                    self.tx_batch.push((tx_dgram, addr));
                    if self.tx_batch.len() >= MAX_BATCH_SIZE {
                        self.flush_tx_batch();
                    }
                }
                Some((Err(err), addr, _, _)) => {
                    self.recycle_tx_buf(tx_dgram);
                    tracing::warn!(
                        client_num = slot_idx,
                        %addr,
                        %err,
                        "failed to build outbound snapshot datagram"
                    );
                }
                None => {
                    self.recycle_tx_buf(tx_dgram);
                }
            }
        }

        // 5. Stream UDP `.pk3` blocks.
        self.pump_udp_downloads(now);

        self.flush_tx_batch();
    }

    /// `SV_SendDownloadMessages` rounds: sends one UDP `.pk3` block per downloading client per
    /// round, starting at a rotating slot, until every client's window
    /// ([`MAX_DOWNLOAD_WINDOW`]) is full or the shared `sv_dlRate` budget for this frame is spent.
    /// Each block travels in its own netchan message.
    fn pump_udp_downloads(&mut self, now: Instant) {
        self.download_rate.refill(now, self.state.config.sv_dl_rate);
        let client_slots = self.state.clients.len();
        if client_slots == 0 {
            return;
        }
        let start = self.download_cursor % client_slots;
        self.download_cursor = (start + 1) % client_slots;
        'rounds: for _ in 0..MAX_DOWNLOAD_WINDOW {
            let mut sent_any = false;
            for offset in 0..client_slots {
                if !self.download_rate.has_allowance() {
                    break 'rounds;
                }
                let slot_idx = (start + offset) % client_slots;
                let Some(msg) = self.state.clients[slot_idx].as_mut().and_then(|client| {
                    if client.is_bot
                        || !matches!(
                            client.state,
                            ClientSlotState::Primed | ClientSlotState::Active
                        )
                        || client.has_unsent_fragments()
                    {
                        return None;
                    }
                    client
                        .download
                        .as_mut()
                        .filter(|dl| dl.is_udp_streaming())?
                        .next_message_at(now)
                }) else {
                    continue;
                };
                let mut tx_dgram = self.pop_tx_buf();
                let Some(client) = self.state.clients[slot_idx].as_mut() else {
                    self.recycle_tx_buf(tx_dgram);
                    continue;
                };
                let addr = client.addr;
                match client.build_paced_outbound_datagram_into(
                    &mut self.msg_writer,
                    None,
                    Some(&msg),
                    None,
                    &self.state.flat_baselines,
                    now,
                    &mut tx_dgram,
                ) {
                    Ok(()) => {
                        self.download_rate.spend(tx_dgram.len());
                        sent_any = true;
                        self.tx_batch.push((tx_dgram, addr));
                        if self.tx_batch.len() >= MAX_BATCH_SIZE {
                            self.flush_tx_batch();
                        }
                    }
                    Err(err) => {
                        self.recycle_tx_buf(tx_dgram);
                        tracing::warn!(
                            client_num = slot_idx,
                            %addr,
                            %err,
                            "failed to build outbound download datagram"
                        );
                    }
                }
            }
            if !sent_any {
                break;
            }
        }
    }

    fn init_territory_engine_if_applicable(
        &mut self,
        egw_manifest: Option<&EgwManifest>,
        map_name: &str,
    ) {
        let Some(manifest) = egw_manifest else {
            return;
        };
        if manifest.territories.is_empty() {
            return;
        }
        // `.egw` maps that author `[[territory]]` regions (such as `iron_valley`) default to
        // Territory mode when voted in from Classic gametypes (e.g. Objective `2`), while still
        // honoring explicit Territory / Frontline / Conquest `g_gametype` settings (`7..=9`).
        let mode = TerritoryMode::from_gametype(self.state.config.gametype)
            .unwrap_or(TerritoryMode::Territory);
        let mut territory_cfg = TerritoryConfig::default();
        if let Some(tl_mins) = self
            .state
            .cvars
            .get_str("timelimit")
            .and_then(|s| s.trim().parse::<f32>().ok())
            && tl_mins.is_finite()
            && tl_mins >= 0.0
        {
            territory_cfg.time_limit_ms = (tl_mins * 60_000.0).round() as i32;
        }
        match TerritoryEngine::from_egw_manifest(manifest, mode, territory_cfg) {
            Ok(mut engine) => {
                engine.ground_synthesized_capture_points(self.state.world.collision());
                let level_time_ms = self.state.level_time_ms;
                self.territory_intermission = false;
                self.territory_match_started = false;
                self.territory_intermission_ready.clear();
                self.territory_selected_spawns.clear();
                self.state.clear_territory_client_syncs();
                self.state.pending_territory_host_events.clear();
                self.state
                    .set_configstring(CS_LEVEL_START_TIME, &level_time_ms.to_string());
                self.state.set_configstring(CS_INTERMISSION, "0");
                self.state.set_configstring(CS_MULTI_MAPWINNER, r"\w\-1");
                self.state.set_configstring(CS_WOLFINFO, r"\gamestate\4");
                self.state.set_configstring(CS_INTERMISSION_START_TIME, "0");
                let _ = self.state.cvars.force_set("gamestate", "4");
                for (idx, val) in engine.encode_configstrings(level_time_ms) {
                    self.state.set_configstring(idx, &val);
                }
                engine.mark_configstrings_encoded(level_time_ms);
                tracing::info!(
                    map = map_name,
                    mode = mode.display_name(),
                    regions = engine.regions().len(),
                    links = engine.links().len(),
                    "initialized territory engine from .egw manifest"
                );
                self.territory_manifest = Some(manifest.clone());
                self.territory_engine = Some(engine);
                self.publish_fireteam_configstrings();
                self.sync_territory_clients_state();
            }
            Err(err) => {
                tracing::warn!(
                    map = map_name,
                    mode = mode.display_name(),
                    %err,
                    "failed to initialize territory engine from .egw manifest"
                );
            }
        }
    }

    fn populate_territory_players_scratch(&mut self) {
        let level_time_ms = self.state.level_time_ms;
        self.territory_players_scratch.clear();
        for (slot_idx, slot) in self.state.clients.iter().enumerate() {
            let Some(client) = slot.as_ref() else {
                continue;
            };
            if client.state != ClientSlotState::Active {
                continue;
            }
            let ps = self.hosts.active().client_player_state(slot_idx as i32);
            let team = team_from_player_state(&ps);
            let alive = is_player_alive_for_territory(&ps);
            let (last_input_ms, _) = *self
                .territory_last_input
                .entry(slot_idx)
                .or_insert((level_time_ms, client.last_usercmd.angles));
            self.territory_players_scratch.push(PlayerPresence {
                client_num: slot_idx as i32,
                team,
                origin: ps.origin,
                alive,
                last_input_ms,
            });
        }
    }

    fn maybe_accelerate_territory_intermission_restart(&mut self) {
        if !self.territory_intermission {
            return;
        }
        let mut active_humans = 0usize;
        let mut ready_humans = 0usize;
        for (slot_idx, slot) in self.state.clients.iter().enumerate() {
            if let Some(client) = slot.as_ref()
                && !client.is_bot
                && ServerState::is_live_client_state(client.state)
            {
                active_humans += 1;
                if self.territory_intermission_ready.contains(&slot_idx) {
                    ready_humans += 1;
                }
            }
        }
        // Exit intermission promptly once every human player is READY or no humans remain.
        if active_humans == 0 || ready_humans >= active_humans {
            let soon = self
                .state
                .level_time_ms
                .saturating_add(TERRITORY_INTERMISSION_READY_DELAY_MS);
            self.restart_time_ms = Some(self.restart_time_ms.map_or(soon, |cur| cur.min(soon)));
        }
    }

    fn tick_territory(&mut self, dt_ms: i32) {
        if self.territory_engine.is_none() || dt_ms <= 0 {
            return;
        }
        if self.territory_intermission {
            self.maybe_accelerate_territory_intermission_restart();
            return;
        }
        self.apply_territory_host_events();
        let level_time_ms = self.state.level_time_ms;
        self.populate_territory_players_scratch();
        let has_team_player = self
            .territory_players_scratch
            .iter()
            .any(|p| p.team != EntityTeam::Neutral);
        if !has_team_player {
            // Do not advance the match clock while waiting for players to join a team, so an
            // empty or spectator-only server never times out into a draw intermission.
            self.sync_territory_clients_from_scratch();
            return;
        }
        if !self.territory_match_started {
            self.territory_match_started = true;
            // Small-population layout (`min_players`): evaluated once per round, counting every
            // connected human and bot (players still loading after a map change included).
            let population = self
                .state
                .clients
                .iter()
                .flatten()
                .filter(|c| ServerState::is_live_client_state(c.state))
                .count();
            if let Some(engine) = self.territory_engine.as_mut() {
                engine.apply_min_players(population);
            }
            self.state
                .set_configstring(CS_LEVEL_START_TIME, &level_time_ms.to_string());
            self.state.set_configstring(CS_WOLFINFO, r"\gamestate\0");
            let _ = self.state.cvars.force_set("gamestate", "0");
        }
        if let Some(engine) = self.territory_engine.as_mut() {
            engine.tick(level_time_ms, dt_ms, &self.territory_players_scratch);
        }
        self.flush_territory_events_and_configstrings_inner(true);
    }

    fn tick_world_bounds(&mut self, dt_ms: i32) {
        if !self
            .world_bounds
            .policy()
            .is_some_and(|p| p.mode.enforces_out_of_bounds())
            || dt_ms <= 0
        {
            return;
        }
        let intermission = self.territory_intermission
            || self.state.get_configstring(CS_INTERMISSION).trim() == "1";

        self.world_bounds_players_scratch.clear();
        for (slot_idx, slot) in self.state.clients.iter().enumerate() {
            let Some(client) = slot.as_ref() else {
                continue;
            };
            if client.state != ClientSlotState::Active {
                continue;
            }
            let cid = slot_idx as i32;
            let ps = self.hosts.active().client_player_state(cid);
            let spectator = is_player_spectator(&ps);
            let alive = !spectator && is_player_alive_for_territory(&ps);
            self.world_bounds_players_scratch
                .push(BoundsPlayerObservation {
                    client_num: cid,
                    origin: ps.origin,
                    alive,
                    spectator,
                });
        }
        let vehicles = self.hosts.active().bounds_vehicle_observations();
        let events = self.world_bounds.tick(
            dt_ms,
            intermission,
            &self.world_bounds_players_scratch,
            &vehicles,
        );
        let level_time_ms = self.state.level_time_ms;
        for event in events {
            match event {
                WorldBoundsEvent::WarnPlayer {
                    client_num,
                    centerprint_cmd,
                    ..
                }
                | WorldBoundsEvent::ClearPlayerWarning {
                    client_num,
                    centerprint_cmd,
                } => {
                    self.state.send_server_command(client_num, &centerprint_cmd);
                }
                WorldBoundsEvent::KillPlayer { client_num, reason } => {
                    self.state
                        .send_server_command(client_num, &format!("cp \"^1Killed: {reason}\""));
                    let killed = self.hosts.active_mut().enforce_out_of_bounds_kill(
                        client_num,
                        level_time_ms,
                        &mut self.state,
                    );
                    if !killed {
                        self.state.cmd_args = CmdArgs::tokenize("kill");
                        let _ = self
                            .hosts
                            .active_mut()
                            .client_command(client_num, &mut self.state);
                    }
                }
                WorldBoundsEvent::EjectAndDestroyVehicle {
                    vehicle_id,
                    occupant_clients,
                    reason,
                } => {
                    for occ in occupant_clients {
                        self.state.send_server_command(
                            occ,
                            &format!("cp \"^1Vehicle destroyed: {reason}\""),
                        );
                    }
                    let _ = self.hosts.active_mut().enforce_out_of_bounds_vehicle(
                        vehicle_id,
                        level_time_ms,
                        &mut self.state,
                    );
                }
            }
        }
    }

    fn seed_initial_territory_sync_for_client(&mut self, slot_idx: usize) {
        let Some(engine) = self.territory_engine.as_mut() else {
            return;
        };
        let team = if slot_idx.is_multiple_of(2) {
            EntityTeam::Axis
        } else {
            EntityTeam::Allies
        };
        let level_time_ms = self.state.level_time_ms;
        let rally_opt = engine.active_rally_spawn_for_player(slot_idx as i32, team, level_time_ms);
        let first_spawn = engine
            .team_base_spawns(team)
            .first()
            .copied()
            .or(rally_opt)
            .map(|opt| {
                let is_rally = matches!(opt.kind, SpawnOptionKind::SquadRally { .. });
                (opt.origin, opt.yaw_deg, is_rally)
            });
        self.state.set_territory_client_sync(
            slot_idx as i32,
            TerritoryClientSync {
                supplied: true,
                preferred_spawn: first_spawn,
            },
        );
    }

    fn sync_territory_clients_from_scratch(&mut self) {
        let Some(engine) = self.territory_engine.as_mut() else {
            return;
        };
        let level_time_ms = self.state.level_time_ms;
        for player in &self.territory_players_scratch {
            let slot_idx = player.client_num as usize;
            let selected = self.territory_selected_spawns.get(&slot_idx).copied();
            let sync = engine.resolve_client_sync_cached(
                player.client_num,
                player.team,
                player.origin,
                level_time_ms,
                selected,
            );
            self.state
                .set_territory_client_sync(player.client_num, sync);
        }
    }

    fn sync_territory_clients_state(&mut self) {
        if self.territory_engine.is_none() {
            return;
        }
        self.populate_territory_players_scratch();
        self.sync_territory_clients_from_scratch();
    }

    fn flush_territory_events_and_configstrings(&mut self) {
        self.flush_territory_events_and_configstrings_inner(false);
    }

    fn flush_territory_events_and_configstrings_inner(&mut self, use_scratch: bool) {
        let level_time_ms = self.state.level_time_ms;
        let (events, encoded) = if let Some(engine) = self.territory_engine.as_mut() {
            (
                engine.drain_events(),
                engine.encode_configstrings_if_dirty(
                    level_time_ms,
                    DEFAULT_TERRITORY_SMOOTH_CONFIGSTRING_INTERVAL_MS,
                ),
            )
        } else {
            return;
        };
        for event in &events {
            self.broadcast_territory_event(event);
        }
        if let Some(encoded) = encoded {
            for (idx, val) in encoded {
                self.state.set_configstring(idx, &val);
            }
        }
        if use_scratch {
            self.sync_territory_clients_from_scratch();
        } else {
            self.sync_territory_clients_state();
        }
    }

    fn broadcast_territory_event(&mut self, event: &TerritoryEvent) {
        let region_name = |idx: usize| -> String {
            self.territory_engine
                .as_ref()
                .and_then(|e| e.region(idx))
                .map_or_else(
                    || format!("Region {}", idx + 1),
                    |r| sanitize_territory_text(&r.name),
                )
        };
        match *event {
            TerritoryEvent::CapturePointFlipped {
                region_idx,
                point_idx,
                new_owner,
                ..
            } => {
                let r_name = region_name(region_idx);
                let pt_name = self
                    .territory_engine
                    .as_ref()
                    .and_then(|e| e.region(region_idx))
                    .and_then(|r| r.capture_points.get(point_idx))
                    .map_or_else(|| "Point".to_owned(), |p| sanitize_territory_text(&p.name));
                let msg = if new_owner == EntityTeam::Neutral {
                    format!("{r_name} ({pt_name}) was neutralized!")
                } else {
                    format!(
                        "{} captured {pt_name} in {r_name}!",
                        territory_team_label(new_owner)
                    )
                };
                self.state
                    .send_server_command(-1, &format!("cpm \"{msg}\""));
            }
            TerritoryEvent::RegionOwnerChanged {
                region_idx,
                old_owner,
                new_owner,
            } => {
                let r_name = region_name(region_idx);
                if new_owner == EntityTeam::Neutral {
                    self.state
                        .send_server_command(-1, &format!("cpm \"{r_name} is now neutral!\""));
                    self.state
                        .send_server_command(-1, &format!("cp \"{r_name} neutralized!\""));
                } else {
                    let new_lbl = territory_team_label(new_owner);
                    let cpm_msg = if old_owner != EntityTeam::Neutral {
                        format!(
                            "{new_lbl} captured {r_name} from {}!",
                            territory_team_label(old_owner)
                        )
                    } else {
                        format!("{new_lbl} captured {r_name}!")
                    };
                    self.state
                        .send_server_command(-1, &format!("cpm \"{cpm_msg}\""));
                    self.state
                        .send_server_command(-1, &format!("cp \"{new_lbl} captured {r_name}!\""));
                    self.state
                        .send_server_command(-1, &format!("print \"{cpm_msg}\\n\""));
                }
            }
            TerritoryEvent::RegionCutOff { region_idx, team } => {
                let r_name = region_name(region_idx);
                let team_lbl = territory_team_label(team);
                self.state.send_server_command(
                    -1,
                    &format!(
                        "cpm \"{team_lbl}'s {r_name} is cut off from HQ! \
                         Spawns and resupply disabled.\""
                    ),
                );
                self.state
                    .send_server_command(-1, &format!("cp \"{r_name} cut off from HQ!\""));
            }
            TerritoryEvent::RegionReconnected { region_idx, team } => {
                let r_name = region_name(region_idx);
                let team_lbl = territory_team_label(team);
                self.state.send_server_command(
                    -1,
                    &format!(
                        "cpm \"{team_lbl}'s {r_name} reconnected to HQ! \
                         Spawns and resupply restored.\""
                    ),
                );
            }
            TerritoryEvent::ForwardSpawnConstructed {
                region_idx, team, ..
            } => {
                let r_name = region_name(region_idx);
                let team_lbl = territory_team_label(team);
                self.state.send_server_command(
                    -1,
                    &format!("cpm \"{team_lbl} constructed a forward spawn in {r_name}!\""),
                );
                self.state.send_server_command(
                    -1,
                    &format!("cp \"{team_lbl} forward spawn built in {r_name}!\""),
                );
            }
            TerritoryEvent::ForwardSpawnDestroyed {
                region_idx, team, ..
            } => {
                let r_name = region_name(region_idx);
                let team_lbl = territory_team_label(team);
                self.state.send_server_command(
                    -1,
                    &format!("cpm \"{team_lbl}'s forward spawn in {r_name} was destroyed!\""),
                );
                self.state.send_server_command(
                    -1,
                    &format!("cp \"{team_lbl} forward spawn destroyed!\""),
                );
            }
            TerritoryEvent::RallyPointPlaced { fireteam_id, team } => {
                let team_lbl = territory_team_label(team);
                let ft_name = self
                    .territory_engine
                    .as_ref()
                    .and_then(|e| e.fireteams.get(fireteam_id))
                    .map_or_else(
                        || format!("#{fireteam_id}"),
                        |ft| sanitize_territory_text(&ft.name),
                    );
                self.state.send_server_command(
                    -1,
                    &format!("cpm \"{team_lbl} squad {ft_name} deployed a rally point!\""),
                );
            }
            TerritoryEvent::RallyPointRemoved { fireteam_id, team } => {
                let team_lbl = territory_team_label(team);
                self.state.send_server_command(
                    -1,
                    &format!("cpm \"{team_lbl} squad #{fireteam_id} rally point removed.\""),
                );
            }
            TerritoryEvent::MatchEnded(outcome) => {
                self.apply_territory_match_ended(outcome);
            }
        }
    }

    fn apply_territory_match_ended(&mut self, outcome: MatchOutcome) {
        self.territory_intermission = true;
        self.territory_intermission_ready.clear();
        let winner_cs = match outcome.winner {
            Some(EntityTeam::Axis) => r"\w\0",
            Some(EntityTeam::Allies) => r"\w\1",
            _ => r"\w\-1",
        };
        self.state.set_configstring(CS_MULTI_MAPWINNER, winner_cs);
        self.state.set_configstring(CS_INTERMISSION, "1");
        self.state.set_configstring(CS_WOLFINFO, r"\gamestate\3");
        self.state.set_configstring(
            CS_INTERMISSION_START_TIME,
            &self.state.level_time_ms.to_string(),
        );
        let _ = self.state.cvars.force_set("gamestate", "3");
        // Schedule automatic round restart when the 60s debriefing timer expires.
        let auto_restart_at = self
            .state
            .level_time_ms
            .saturating_add(TERRITORY_INTERMISSION_DURATION_MS);
        self.restart_time_ms = Some(
            self.restart_time_ms
                .map_or(auto_restart_at, |cur| cur.min(auto_restart_at)),
        );
        let reason_str = match outcome.reason {
            WinReason::EnemyHqCaptured => "Enemy HQ captured",
            WinReason::DominanceHold => "Dominance hold",
            WinReason::TicketsExhausted => "Tickets exhausted",
            WinReason::TimeLimit => "Time limit reached",
        };
        let msg = match outcome.winner {
            Some(winner) => format!("{} win! ({reason_str})", territory_team_label(winner)),
            None => format!("Match ended in a draw! ({reason_str})"),
        };
        self.state.send_server_command(-1, &format!("cp \"{msg}\""));
        self.state
            .send_server_command(-1, &format!("cpm \"{msg}\""));
        self.state
            .send_server_command(-1, &format!("print \"{msg}\\n\""));
    }

    fn apply_territory_host_events(&mut self) {
        let host_events = std::mem::take(&mut self.state.pending_territory_host_events);
        if host_events.is_empty() || self.territory_engine.is_none() {
            return;
        }
        let level_time_ms = self.state.level_time_ms;
        for raw in host_events {
            if let Some(cid_str) = raw.strip_prefix("rally_consumed:")
                && let Ok(cid) = cid_str.parse::<i32>()
                && let Some(engine) = self.territory_engine.as_mut()
            {
                let _ = engine.consume_rally_spawn(cid, level_time_ms);
            } else if let Some(cid_str) = raw.strip_prefix("player_died:")
                && let Ok(cid) = cid_str.parse::<i32>()
            {
                let ps = self.hosts.active().client_player_state(cid);
                let victim_team = team_from_player_state(&ps);
                if let Some(engine) = self.territory_engine.as_mut() {
                    engine.record_player_death(victim_team);
                }
            } else if let Some(rest) = raw.strip_prefix("pliers:") {
                let mut parts = rest.split(':');
                if let (Some(cid), Some(dt_secs)) = (
                    parts.next().and_then(|s| s.parse::<i32>().ok()),
                    parts.next().and_then(|s| s.parse::<f32>().ok()),
                ) {
                    let ps = self.hosts.active().client_player_state(cid);
                    let team = team_from_player_state(&ps);
                    let alive = is_player_alive_for_territory(&ps);
                    let is_engineer = i32::from(ps.stats[STAT_PLAYER_CLASS]) == PC_ENGINEER;
                    if alive
                        && is_engineer
                        && team != EntityTeam::Neutral
                        && dt_secs > 0.0
                        && let Some(engine) = self.territory_engine.as_mut()
                        && let Some(fs_id) = engine
                            .forward_spawns()
                            .values()
                            .filter(|fs| {
                                fs.team == team
                                    && (!fs.constructed || fs.health < fs.max_health)
                                    && fs.origin.distance(ps.origin) <= FORWARD_SPAWN_WORK_RADIUS
                            })
                            .min_by(|a, b| {
                                a.origin
                                    .distance_squared(ps.origin)
                                    .total_cmp(&b.origin.distance_squared(ps.origin))
                            })
                            .map(|fs| fs.id)
                    {
                        let _ = engine.contribute_forward_spawn_build(
                            fs_id,
                            team,
                            true,
                            dt_secs * FORWARD_SPAWN_BUILD_PCT_PER_SEC,
                        );
                    }
                }
            } else if let Some(rest) = raw.strip_prefix("spawn_gate:") {
                // `command_post` objective gates from the Native host (S2).
                if let Some((region_id, open)) = rest.rsplit_once(':')
                    && let Some(engine) = self.territory_engine.as_mut()
                {
                    let _ = engine.set_region_spawn_gate(region_id, open == "1");
                }
            } else if let Some(rest) = raw.strip_prefix("explosion:") {
                let mut parts = rest.split(':');
                if let (Some(cid), Some(x), Some(y), Some(z), Some(radius), Some(damage)) = (
                    parts.next().and_then(|s| s.parse::<i32>().ok()),
                    parts.next().and_then(|s| s.parse::<f32>().ok()),
                    parts.next().and_then(|s| s.parse::<f32>().ok()),
                    parts.next().and_then(|s| s.parse::<f32>().ok()),
                    parts.next().and_then(|s| s.parse::<f32>().ok()),
                    parts.next().and_then(|s| s.parse::<i32>().ok()),
                ) {
                    let ps = self.hosts.active().client_player_state(cid);
                    let attacker_team = team_from_player_state(&ps);
                    self.apply_territory_explosion(
                        attacker_team,
                        Vec3::new(x, y, z),
                        radius,
                        damage,
                    );
                }
            }
        }
    }

    fn apply_territory_explosion(
        &mut self,
        attacker_team: EntityTeam,
        impact: Vec3,
        radius: f32,
        damage: i32,
    ) {
        if attacker_team == EntityTeam::Neutral
            || !impact.is_finite()
            || !radius.is_finite()
            || radius <= 0.0
            || damage <= 0
        {
            return;
        }
        let Some(engine) = self.territory_engine.as_mut() else {
            return;
        };
        let r_sq = radius * radius;
        let fs_targets: Vec<u32> = engine
            .forward_spawns()
            .values()
            .filter(|fs| {
                attacker_team.is_enemy_of(fs.team) && fs.origin.distance_squared(impact) <= r_sq
            })
            .map(|fs| fs.id)
            .collect();
        for fs_id in fs_targets {
            engine.damage_forward_spawn(fs_id, attacker_team, damage, true);
        }
        let rally_targets: Vec<u16> = engine
            .rally_points()
            .values()
            .filter(|r| {
                attacker_team.is_enemy_of(r.team) && r.origin.distance_squared(impact) <= r_sq
            })
            .map(|r| r.fireteam_id)
            .collect();
        for ft_id in rally_targets {
            engine.damage_rally_point(ft_id, attacker_team, damage);
        }
    }

    fn handle_territory_setspawnpt(&mut self, slot_idx: usize, args: &CmdArgs) {
        let cid = slot_idx as i32;
        if args.argc() < 2 {
            self.state.send_server_command(
                cid,
                "cpm \"Usage: setspawnpt <0|region_id|index|forward|rally>\"",
            );
            return;
        }
        let ps = self.hosts.active().client_player_state(cid);
        let team = team_from_player_state(&ps);
        if team == EntityTeam::Neutral {
            self.state
                .send_server_command(cid, "cpm \"Join a team before selecting a spawn point.\"");
            return;
        }
        let target = args.argv(1).trim();
        let level_time_ms = self.state.level_time_ms;
        let Some(engine) = self.territory_engine.as_ref() else {
            return;
        };
        let available = engine.available_spawns_for_player(cid, team, level_time_ms);

        enum SpawnDecision {
            Selected(TerritorySpawnChoice, String),
            ClearAuto,
            Rejected(String),
        }

        let decision = if target == "0"
            || target.eq_ignore_ascii_case("auto")
            || target.eq_ignore_ascii_case("default")
        {
            SpawnDecision::ClearAuto
        } else if target.eq_ignore_ascii_case("rally")
            || target.eq_ignore_ascii_case("r")
            || target.eq_ignore_ascii_case("squad")
        {
            if available
                .iter()
                .any(|opt| matches!(opt.kind, SpawnOptionKind::SquadRally { .. }))
            {
                SpawnDecision::Selected(
                    TerritorySpawnChoice::SquadRally,
                    "Spawn point set to Squad Rally.".to_owned(),
                )
            } else {
                let blocked = engine
                    .fireteams
                    .fireteam_of(cid)
                    .and_then(|ft| engine.rally_points().get(&ft.id))
                    .is_some_and(|r| r.enemy_blocked);
                let reason = if blocked {
                    "Squad rally point is blocked by nearby enemies."
                } else {
                    "No active squad rally point available."
                };
                SpawnDecision::Rejected(reason.to_owned())
            }
        } else if target.eq_ignore_ascii_case("forward")
            || target.eq_ignore_ascii_case("fspawn")
            || target.eq_ignore_ascii_case("fs")
        {
            if let Some(SpawnOptionKind::ForwardSpawn {
                forward_spawn_id, ..
            }) = available.iter().find_map(|opt| {
                matches!(opt.kind, SpawnOptionKind::ForwardSpawn { .. }).then_some(opt.kind)
            }) {
                SpawnDecision::Selected(
                    TerritorySpawnChoice::ForwardSpawn(forward_spawn_id),
                    "Spawn point set to Forward Spawn.".to_owned(),
                )
            } else {
                let has_cutoff_fs = engine.forward_spawns().values().any(|fs| {
                    fs.constructed
                        && fs.team == team
                        && !engine.can_spawn_in_region(team, fs.region_idx)
                });
                let msg = if has_cutoff_fs {
                    "Cannot spawn at forward spawn: region is cut off from HQ!"
                } else {
                    "No constructed forward spawn available."
                };
                SpawnDecision::Rejected(msg.to_owned())
            }
        } else if let Some(r_idx) = engine.region_index(target) {
            let region = &engine.regions()[r_idx];
            let r_name = sanitize_territory_text(&region.name);
            if region.owner != team {
                SpawnDecision::Rejected(format!(
                    "Cannot spawn in {r_name}: not controlled by your team."
                ))
            } else if !region.supplied {
                SpawnDecision::Rejected(format!(
                    "Cannot spawn in {r_name}: region is cut off from HQ!"
                ))
            } else if let Some(fs_id) = available.iter().find_map(|opt| match opt.kind {
                SpawnOptionKind::ForwardSpawn {
                    forward_spawn_id,
                    region_idx,
                } if region_idx == r_idx => Some(forward_spawn_id),
                _ => None,
            }) {
                SpawnDecision::Selected(
                    TerritorySpawnChoice::ForwardSpawn(fs_id),
                    format!("Spawn point set to {r_name} forward spawn."),
                )
            } else if available.iter().any(|opt| {
                matches!(
                    opt.kind,
                    SpawnOptionKind::RegionSpawn { region_idx } if region_idx == r_idx
                )
            }) {
                SpawnDecision::Selected(
                    TerritorySpawnChoice::Region(r_idx),
                    format!("Spawn point set to {r_name}."),
                )
            } else {
                SpawnDecision::Rejected(format!("No spawn points available in {r_name}."))
            }
        } else if let Ok(one_based) = target.parse::<usize>()
            && one_based >= 1
        {
            if let Some(opt) = available.get(one_based - 1) {
                match opt.kind {
                    SpawnOptionKind::RegionSpawn { region_idx } => {
                        let r_name = sanitize_territory_text(&engine.regions()[region_idx].name);
                        SpawnDecision::Selected(
                            TerritorySpawnChoice::Region(region_idx),
                            format!("Spawn point set to {r_name}."),
                        )
                    }
                    SpawnOptionKind::ForwardSpawn {
                        forward_spawn_id,
                        region_idx,
                    } => {
                        let r_name = sanitize_territory_text(&engine.regions()[region_idx].name);
                        SpawnDecision::Selected(
                            TerritorySpawnChoice::ForwardSpawn(forward_spawn_id),
                            format!("Spawn point set to {r_name} forward spawn."),
                        )
                    }
                    SpawnOptionKind::SquadRally { .. } => SpawnDecision::Selected(
                        TerritorySpawnChoice::SquadRally,
                        "Spawn point set to Squad Rally.".to_owned(),
                    ),
                }
            } else if let Some(region) = engine.region(one_based - 1) {
                let r_name = sanitize_territory_text(&region.name);
                if region.owner == team && !region.supplied {
                    SpawnDecision::Rejected(format!(
                        "Cannot spawn in {r_name}: region is cut off from HQ!"
                    ))
                } else if region.owner != team {
                    SpawnDecision::Rejected(format!(
                        "Cannot spawn in {r_name}: not controlled by your team."
                    ))
                } else {
                    SpawnDecision::Rejected(format!("No spawn points available in {r_name}."))
                }
            } else {
                SpawnDecision::Rejected(format!("Unknown spawn point '{one_based}'."))
            }
        } else {
            SpawnDecision::Rejected(format!(
                "Unknown spawn point '{}'.",
                sanitize_territory_text(target)
            ))
        };

        match decision {
            SpawnDecision::Selected(choice, msg) => {
                self.territory_selected_spawns.insert(slot_idx, choice);
                self.sync_territory_clients_state();
                self.state
                    .send_server_command(cid, &format!("cpm \"{msg}\""));
            }
            SpawnDecision::ClearAuto => {
                self.territory_selected_spawns.remove(&slot_idx);
                self.sync_territory_clients_state();
                self.state
                    .send_server_command(cid, "cpm \"Spawn point set to auto.\"");
            }
            SpawnDecision::Rejected(msg) => {
                self.state
                    .send_server_command(cid, &format!("cpm \"{msg}\""));
            }
        }
    }

    fn handle_territory_rally(&mut self, slot_idx: usize) {
        let cid = slot_idx as i32;
        let ps = self.hosts.active().client_player_state(cid);
        let team = team_from_player_state(&ps);
        if !is_player_alive_for_territory(&ps) || team == EntityTeam::Neutral {
            self.state.send_server_command(
                cid,
                "cpm \"You must be alive on a team to deploy a rally point.\"",
            );
            return;
        }
        self.populate_territory_players_scratch();
        let level_time_ms = self.state.level_time_ms;
        let result = {
            let Some(engine) = self.territory_engine.as_mut() else {
                return;
            };
            let Some(r_idx) = engine.region_at_position(ps.origin) else {
                self.state.send_server_command(
                    cid,
                    "cpm \"Cannot deploy rally point: move inside a friendly supplied region.\"",
                );
                return;
            };
            let region = &engine.regions()[r_idx];
            if region.owner != team {
                self.state.send_server_command(
                    cid,
                    "cpm \"Cannot deploy rally point: region is not controlled by your team.\"",
                );
                return;
            }
            if !region.supplied {
                self.state.send_server_command(
                    cid,
                    "cpm \"Cannot deploy rally point: region is cut off from HQ!\"",
                );
                return;
            }
            engine.place_squad_rally_point(
                cid,
                ps.origin,
                ps.viewangles.y,
                level_time_ms,
                &self.territory_players_scratch,
            )
        };
        match result {
            Ok(_) => {
                self.flush_territory_events_and_configstrings();
                self.state
                    .send_server_command(cid, "cpm \"Squad rally point deployed!\"");
            }
            Err(err) => {
                let msg = sanitize_territory_text(&err.to_string());
                self.state
                    .send_server_command(cid, &format!("cpm \"{msg}\""));
            }
        }
    }

    fn handle_territory_construct_spawn(&mut self, slot_idx: usize) {
        let cid = slot_idx as i32;
        let ps = self.hosts.active().client_player_state(cid);
        let team = team_from_player_state(&ps);
        if !is_player_alive_for_territory(&ps) || team == EntityTeam::Neutral {
            self.state.send_server_command(
                cid,
                "cpm \"You must be alive on a team to construct a forward spawn.\"",
            );
            return;
        }
        let is_engineer = i32::from(ps.stats[STAT_PLAYER_CLASS]) == PC_ENGINEER;
        let Some(engine) = self.territory_engine.as_mut() else {
            return;
        };
        let Some(r_idx) = engine.region_at_position(ps.origin) else {
            self.state.send_server_command(
                cid,
                "cpm \"Move inside a friendly supplied region to build a forward spawn.\"",
            );
            return;
        };
        let existing = engine
            .forward_spawns()
            .values()
            .find(|fs| fs.region_idx == r_idx && fs.team == team)
            .map(|fs| (fs.id, fs.origin, fs.constructed, fs.health, fs.max_health));

        if let Some((fs_id, origin, constructed, health, max_health)) = existing {
            if constructed && health >= max_health {
                self.state.send_server_command(
                    cid,
                    "cpm \"This region already has an active forward spawn.\"",
                );
                return;
            }
            if origin.distance(ps.origin) > FORWARD_SPAWN_WORK_RADIUS {
                self.state.send_server_command(
                    cid,
                    "cpm \"Move closer to the forward spawn to build or repair it.\"",
                );
                return;
            }
            match engine.contribute_forward_spawn_build(
                fs_id,
                team,
                is_engineer,
                FORWARD_SPAWN_COMMAND_STEP_PCT,
            ) {
                Ok(now_built) => {
                    let pct = engine
                        .forward_spawns()
                        .get(&fs_id)
                        .map_or(100, |fs| fs.build_progress.round() as i32);
                    self.flush_territory_events_and_configstrings();
                    if now_built {
                        self.state
                            .send_server_command(cid, "cpm \"Forward spawn completed!\"");
                    } else {
                        self.state.send_server_command(
                            cid,
                            &format!("cpm \"Forward spawn progress: {pct}%.\""),
                        );
                    }
                }
                Err(err) => {
                    let msg = sanitize_territory_text(&err.to_string());
                    self.state
                        .send_server_command(cid, &format!("cpm \"{msg}\""));
                }
            }
            return;
        }

        match engine.start_forward_spawn(team, r_idx, ps.origin, ps.viewangles.y, is_engineer) {
            Ok(fs_id) => {
                let built = engine
                    .contribute_forward_spawn_build(
                        fs_id,
                        team,
                        is_engineer,
                        FORWARD_SPAWN_COMMAND_STEP_PCT,
                    )
                    .unwrap_or(false);
                self.flush_territory_events_and_configstrings();
                if built {
                    self.state
                        .send_server_command(cid, "cpm \"Forward spawn completed!\"");
                } else {
                    self.state.send_server_command(
                        cid,
                        "cpm \"Forward spawn started (25%). Use pliers or construct_spawn.\"",
                    );
                }
            }
            Err(err) => {
                let msg = sanitize_territory_text(&err.to_string());
                self.state
                    .send_server_command(cid, &format!("cpm \"{msg}\""));
            }
        }
    }

    fn handle_territory_sabotage(&mut self, slot_idx: usize) {
        let cid = slot_idx as i32;
        let ps = self.hosts.active().client_player_state(cid);
        let team = team_from_player_state(&ps);
        if !is_player_alive_for_territory(&ps) || team == EntityTeam::Neutral {
            return;
        }
        self.apply_territory_explosion(team, ps.origin, FORWARD_SPAWN_WORK_RADIUS, 300);
        self.flush_territory_events_and_configstrings();
    }

    fn handle_territory_fireteam(&mut self, slot_idx: usize, args: &CmdArgs) {
        let cid = slot_idx as i32;
        let ps = self.hosts.active().client_player_state(cid);
        let team = team_from_player_state(&ps);
        if team == EntityTeam::Neutral {
            self.state.send_server_command(
                cid,
                "cpm \"Join Axis or Allies before using fireteam commands.\"",
            );
            return;
        }
        let sub = args.argv(1);
        if sub.eq_ignore_ascii_case("create") {
            let private = args.argc() >= 3
                && (args.argv(2).eq_ignore_ascii_case("private") || args.argv(2) == "1");
            let res = self
                .territory_engine
                .as_mut()
                .map(|e| e.fireteams.create_fireteam(team, cid, private));
            match res {
                Some(Ok(ft_id)) => {
                    let ft_name = self
                        .territory_engine
                        .as_ref()
                        .and_then(|e| e.fireteams.get(ft_id))
                        .map_or("Fireteam", |f| f.name.as_str())
                        .to_owned();
                    self.publish_fireteam_configstrings();
                    self.sync_territory_clients_state();
                    self.state
                        .send_server_command(cid, &format!("cpm \"Created fireteam {ft_name}.\""));
                }
                Some(Err(err)) => {
                    let msg = sanitize_territory_text(&err.to_string());
                    self.state
                        .send_server_command(cid, &format!("cpm \"{msg}\""));
                }
                None => {}
            }
        } else if sub.eq_ignore_ascii_case("invite") {
            if args.argc() < 3 {
                self.state
                    .send_server_command(cid, "cpm \"Usage: fireteam invite <slot|name>\"");
                return;
            }
            let Some((target_slot, target_name)) = self.resolve_live_client_target(args.argv(2))
            else {
                self.state
                    .send_server_command(cid, "cpm \"Player not found.\"");
                return;
            };
            let target_cid = target_slot as i32;
            let target_ps = self.hosts.active().client_player_state(target_cid);
            if team_from_player_state(&target_ps) != team {
                self.state
                    .send_server_command(cid, "cpm \"Cannot invite an opposing team player.\"");
                return;
            }
            let Some(engine) = self.territory_engine.as_mut() else {
                return;
            };
            let Some(ft) = engine.fireteams.fireteam_of(cid) else {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            };
            if ft.leader_client_num != cid {
                self.state
                    .send_server_command(cid, "cpm \"Only the fireteam leader can invite.\"");
                return;
            }
            let ft_id = ft.id;
            let ft_name = ft.name.clone();
            match engine.fireteams.join_fireteam(ft_id, target_cid, team) {
                Ok(()) => {
                    if self
                        .state
                        .clients
                        .get(target_slot)
                        .and_then(Option::as_ref)
                        .is_some_and(|c| c.is_bot)
                    {
                        self.bot_runtime.on_bot_joined_fireteam(
                            target_slot,
                            ft_id,
                            cid,
                            self.state.level_time_ms,
                        );
                    }
                    self.publish_fireteam_configstrings();
                    self.sync_territory_clients_state();
                    let safe_name = sanitize_territory_text(&target_name);
                    self.state.send_server_command(
                        cid,
                        &format!("cpm \"Added {safe_name} to fireteam {ft_name}.\""),
                    );
                    self.state.send_server_command(
                        target_cid,
                        &format!("cpm \"Joined fireteam {ft_name}.\""),
                    );
                }
                Err(err) => {
                    let msg = sanitize_territory_text(&err.to_string());
                    self.state
                        .send_server_command(cid, &format!("cpm \"{msg}\""));
                }
            }
        } else if sub.eq_ignore_ascii_case("apply") {
            if args.argc() < 3 {
                self.state
                    .send_server_command(cid, "cpm \"Usage: fireteam apply <id|name>\"");
                return;
            }
            let token = args.argv(2).trim().to_owned();
            let target_from_client = self
                .resolve_live_client_target(&token)
                .map(|(s, _)| s as i32);
            let Some(engine) = self.territory_engine.as_mut() else {
                return;
            };
            let resolved_ft =
                resolve_fireteam_for_team(&engine.fireteams, team, &token, target_from_client);
            let Some((ft_id, ft_name, is_private)) = resolved_ft else {
                self.state
                    .send_server_command(cid, "cpm \"Fireteam not found on your team.\"");
                return;
            };
            if is_private {
                self.state.send_server_command(
                    cid,
                    &format!("cpm \"Fireteam {ft_name} is private; request an invite.\""),
                );
                return;
            }
            match engine.fireteams.join_fireteam(ft_id, cid, team) {
                Ok(()) => {
                    self.publish_fireteam_configstrings();
                    self.sync_territory_clients_state();
                    self.state
                        .send_server_command(cid, &format!("cpm \"Joined fireteam {ft_name}.\""));
                }
                Err(err) => {
                    let msg = sanitize_territory_text(&err.to_string());
                    self.state
                        .send_server_command(cid, &format!("cpm \"{msg}\""));
                }
            }
        } else if sub.eq_ignore_ascii_case("leave") {
            let Some(engine) = self.territory_engine.as_mut() else {
                return;
            };
            if engine.fireteams.fireteam_of(cid).is_none() {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            }
            let _ = engine.fireteams.leave_fireteam(cid);
            self.publish_fireteam_configstrings();
            self.sync_territory_clients_state();
            self.state
                .send_server_command(cid, "cpm \"Left fireteam.\"");
        } else if sub.eq_ignore_ascii_case("disband") {
            let Some(engine) = self.territory_engine.as_mut() else {
                return;
            };
            let Some(ft) = engine.fireteams.fireteam_of(cid) else {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            };
            if ft.leader_client_num != cid {
                self.state
                    .send_server_command(cid, "cpm \"Only the fireteam leader can disband.\"");
                return;
            }
            let members = ft.members.clone();
            let ft_name = ft.name.clone();
            for member in &members {
                let _ = engine.fireteams.leave_fireteam(*member);
            }
            self.publish_fireteam_configstrings();
            self.sync_territory_clients_state();
            for member in members {
                self.state.send_server_command(
                    member,
                    &format!("cpm \"Fireteam {ft_name} was disbanded.\""),
                );
            }
        } else if sub.eq_ignore_ascii_case("kick") {
            if args.argc() < 3 {
                self.state
                    .send_server_command(cid, "cpm \"Usage: fireteam kick <slot|name>\"");
                return;
            }
            let target_client = self
                .resolve_live_client_target(args.argv(2))
                .map(|(s, _)| s as i32)
                .or_else(|| args.argv(2).trim().parse::<i32>().ok());
            let Some(target_cid) = target_client else {
                self.state
                    .send_server_command(cid, "cpm \"Player not found.\"");
                return;
            };
            let Some(engine) = self.territory_engine.as_mut() else {
                return;
            };
            let Some(ft) = engine.fireteams.fireteam_of(cid) else {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            };
            if ft.leader_client_num != cid {
                self.state
                    .send_server_command(cid, "cpm \"Only the fireteam leader can kick.\"");
                return;
            }
            if target_cid == cid || !ft.members.contains(&target_cid) {
                self.state
                    .send_server_command(cid, "cpm \"Target is not a member of your fireteam.\"");
                return;
            }
            let ft_name = ft.name.clone();
            let _ = engine.fireteams.leave_fireteam(target_cid);
            self.publish_fireteam_configstrings();
            self.sync_territory_clients_state();
            self.state.send_server_command(
                target_cid,
                &format!("cpm \"You were kicked from fireteam {ft_name}.\""),
            );
            self.state.send_server_command(
                cid,
                &format!("cpm \"Removed slot {target_cid} from fireteam {ft_name}.\""),
            );
        } else if sub.eq_ignore_ascii_case("promote") || sub.eq_ignore_ascii_case("admin") {
            if args.argc() < 3 {
                self.state
                    .send_server_command(cid, "cpm \"Usage: fireteam promote <slot|name>\"");
                return;
            }
            let target_client = self
                .resolve_live_client_target(args.argv(2))
                .map(|(s, _)| s as i32)
                .or_else(|| args.argv(2).trim().parse::<i32>().ok());
            let Some(target_cid) = target_client else {
                self.state
                    .send_server_command(cid, "cpm \"Player not found.\"");
                return;
            };
            let Some(engine) = self.territory_engine.as_mut() else {
                return;
            };
            let Some(ft) = engine.fireteams.fireteam_of(cid) else {
                self.state
                    .send_server_command(cid, "cpm \"You are not in a fireteam.\"");
                return;
            };
            if ft.leader_client_num != cid {
                self.state
                    .send_server_command(cid, "cpm \"Only the fireteam leader can promote.\"");
                return;
            }
            if target_cid == cid || !ft.members.contains(&target_cid) {
                self.state
                    .send_server_command(cid, "cpm \"Target is not a member of your fireteam.\"");
                return;
            }
            let ft_id = ft.id;
            let ft_team = ft.team;
            let ft_name = ft.name.clone();
            let other_members: Vec<i32> = ft
                .members
                .iter()
                .copied()
                .filter(|&m| m != target_cid)
                .collect();
            for member in &other_members {
                let _ = engine.fireteams.leave_fireteam(*member);
            }
            for member in &other_members {
                let _ = engine.fireteams.join_fireteam(ft_id, *member, ft_team);
            }
            self.publish_fireteam_configstrings();
            self.sync_territory_clients_state();
            self.state.send_server_command(
                target_cid,
                &format!("cpm \"You were promoted to leader of fireteam {ft_name}.\""),
            );
            self.state.send_server_command(
                cid,
                &format!("cpm \"Promoted slot {target_cid} to leader of {ft_name}.\""),
            );
        } else {
            self.state.send_server_command(
                cid,
                "cpm \"Usage: fireteam <create|invite|apply|leave|disband|kick|promote> [target]\"",
            );
        }
    }

    fn on_territory_client_team_changed(&mut self, slot_idx: usize) {
        let cid = slot_idx as i32;
        let ps = self.hosts.active().client_player_state(cid);
        let new_team = team_from_player_state(&ps);
        let left_fireteam = if let Some(engine) = self.territory_engine.as_mut() {
            if engine
                .fireteams
                .fireteam_of(cid)
                .is_some_and(|ft| ft.team != new_team)
            {
                let _ = engine.fireteams.leave_fireteam(cid);
                true
            } else {
                false
            }
        } else {
            false
        };
        if left_fireteam {
            self.territory_selected_spawns.remove(&slot_idx);
            self.publish_fireteam_configstrings();
        }
        self.sync_territory_clients_state();
    }

    fn publish_fireteam_configstrings(&mut self) {
        let is_native = self.state.mode == EtGoldServerMode::Native;
        let max_slots = if is_native {
            usize::from(MAX_CLASSIC_FIRETEAMS + MAX_FIRETEAMS_EXT)
        } else {
            usize::from(MAX_CLASSIC_FIRETEAMS)
        };
        let mut updates: Vec<(u16, String)> = Vec::new();
        let Some(engine) = self.territory_engine.as_ref() else {
            return;
        };
        for slot in 0..max_slots {
            let cs_idx = if slot < usize::from(MAX_CLASSIC_FIRETEAMS) {
                CS_FIRETEAMS + slot as u16
            } else {
                CS_FIRETEAMS_EXT + (slot as u16 - MAX_CLASSIC_FIRETEAMS)
            };
            let existing = self.state.world.get_configstring(cs_idx);
            if let Some(ft) = engine.fireteams.get(slot as u16) {
                let mut bits = 0u128;
                for &m in &ft.members {
                    if (0..128).contains(&m) {
                        bits |= 1u128 << (m as u32);
                    }
                }
                let mask = if is_native {
                    format!("{bits:032x}")
                } else {
                    format!("{:016x}", bits as u64)
                };
                let offset = usize::from(ft.id) % MAX_NATIVE_FIRETEAMS_PER_TEAM;
                let callsign = match ft.team {
                    EntityTeam::Axis if is_native => NATIVE_FIRETEAM_NAMES_AXIS[offset],
                    EntityTeam::Allies if is_native => NATIVE_FIRETEAM_NAMES_ALLIES[offset],
                    _ => ft.name.as_str(),
                };
                let team_wire = match ft.team {
                    EntityTeam::Axis => 1,
                    EntityTeam::Allies => 2,
                    EntityTeam::Neutral => 0,
                };
                let payload = format!(
                    r"\id\{}\l\{}\p\{}\n\{}\t\{}\c\{}",
                    ft.id,
                    ft.leader_client_num,
                    u8::from(ft.private),
                    sanitize_territory_text(callsign),
                    team_wire,
                    mask
                );
                if existing != payload {
                    updates.push((cs_idx, payload));
                }
            } else if !existing.is_empty()
                && (slot < usize::from(MAX_CLASSIC_FIRETEAMS) || existing.starts_with(r"\id\"))
                && existing != r"\id\-1"
            {
                updates.push((cs_idx, r"\id\-1".to_owned()));
            }
        }
        for (idx, val) in updates {
            self.state.set_configstring(idx, &val);
        }
    }

    fn drain_and_evaluate_combat_events(&mut self) {
        let events = self.hosts.active_mut().drain_combat_events();
        let track_bot_senses = self.bot_runtime.manager.bot_count() > 0;
        for event in events {
            if track_bot_senses {
                let attacker_ps = self.hosts.active().client_player_state(event.attacker);
                let kind = if event.indirect {
                    SensoryEventKind::Explosion
                } else if event.hit && event.damage > 0 {
                    SensoryEventKind::IncomingDamage
                } else {
                    SensoryEventKind::Gunfire
                };
                self.bot_runtime.record_sensory_event(SensoryEvent {
                    server_time_ms: event.time_ms,
                    source_id: Some(event.attacker),
                    origin: attacker_ps.origin,
                    kind,
                });
            }
            let attacker_slot = usize::try_from(event.attacker).ok();
            let aimed_at_hidden = if event.hit
                && event.victim >= 0
                && !event.indirect
                && self.state.mode == EtGoldServerMode::Native
            {
                let attacker_team = team_from_player_state(
                    &self.hosts.active().client_player_state(event.attacker),
                );
                let victim_team =
                    team_from_player_state(&self.hosts.active().client_player_state(event.victim));
                if attacker_team.is_enemy_of(victim_team) {
                    attacker_slot.and_then(|slot| {
                        let client = self.state.clients.get(slot)?.as_ref()?;
                        if client.state == ClientSlotState::Active
                            && client.netchan.outgoing_sequence > 1
                            && !client.interest_state.is_enemy_emitted(event.victim)
                        {
                            Some(event.victim)
                        } else {
                            None
                        }
                    })
                } else {
                    None
                }
            } else {
                None
            };

            if self
                .suspicion
                .record_combat_event(&event, None, aimed_at_hidden)
            {
                let player_name = attacker_slot
                    .and_then(|slot| self.state.clients.get(slot))
                    .and_then(Option::as_ref)
                    .map_or_else(
                        || format!("slot_{}", event.attacker),
                        |c| c.name().to_owned(),
                    );
                let score = self.suspicion.score(event.attacker);
                let reason = format!(
                    "auto-flagged: suspicion score {score:.1} (slot {})",
                    event.attacker
                );
                let clip = self.demo_buffer.capture_clip(
                    event.attacker,
                    self.state.world.map_name.clone(),
                    reason.clone(),
                    DEFAULT_EVIDENCE_CLIP_WINDOW_MS,
                );
                let clip_id = self.admin_review.record_flag_with_clip(
                    event.attacker,
                    player_name,
                    score,
                    reason,
                    clip,
                );
                tracing::info!(
                    client_num = event.attacker,
                    score,
                    clip_id,
                    "flagged player for admin review with evidence clip"
                );
            }
        }
    }

    fn periodic_fingerprint_maintenance(&mut self, now: Instant) {
        if !self.state.fingerprint_enabled {
            return;
        }
        let now_epoch = current_unix_epoch_secs();
        if now.saturating_duration_since(self.last_fingerprint_purge_at)
            >= FINGERPRINT_PURGE_INTERVAL
        {
            self.last_fingerprint_purge_at = now;
            let purged = self.fingerprints.purge_expired(now_epoch);
            if purged > 0 {
                self.persist_fingerprints();
            }
        }

        let slot_count = self.state.clients.len();
        if slot_count == 0 {
            return;
        }
        let start = self.fingerprint_eval_cursor % slot_count;
        let mut due_slots = [0usize; MAX_FINGERPRINT_EVALS_PER_TICK];
        let mut due_count = 0usize;
        let mut scanned = 0usize;
        for offset in 0..slot_count {
            scanned = offset + 1;
            let slot_idx = (start + offset) % slot_count;
            if let Some(client) = self.state.clients[slot_idx].as_mut()
                && !client.is_bot
                && client.state == ClientSlotState::Active
                && now.saturating_duration_since(client.last_fingerprint_eval_at)
                    >= FINGERPRINT_EVAL_INTERVAL
            {
                client.last_fingerprint_eval_at = now;
                due_slots[due_count] = slot_idx;
                due_count += 1;
                if due_count >= MAX_FINGERPRINT_EVALS_PER_TICK {
                    break;
                }
            }
        }
        self.fingerprint_eval_cursor = (start + scanned) % slot_count;
        for &slot_idx in &due_slots[..due_count] {
            self.update_client_fingerprint(slot_idx, now_epoch, true);
        }
    }

    fn update_client_fingerprint(
        &mut self,
        slot_idx: usize,
        now_epoch_secs: u64,
        allow_actions: bool,
    ) {
        let Some((record_id, addr, player_name, guid, handshake, clock_skew, input_signature)) =
            self.state
                .clients
                .get(slot_idx)
                .and_then(Option::as_ref)
                .and_then(|c| {
                    let id = c.fingerprint_id.clone()?;
                    let handshake = c
                        .handshake_signal
                        .clone()
                        .unwrap_or_else(|| HandshakeSignal::from_connect(&c.userinfo, 0, 0));
                    let guid = c
                        .userinfo
                        .get("cl_guid")
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned);
                    Some((
                        id,
                        c.addr,
                        c.name().to_owned(),
                        guid,
                        handshake,
                        c.clock_skew.estimate(),
                        c.input_signature.estimate(),
                    ))
                })
        else {
            return;
        };

        let network = NetworkSignal::new(addr.ip(), None, false);
        let updated = if let Some(existing) = self.fingerprints.get(&record_id).cloned() {
            let mut names = existing.identity.names;
            if !names.iter().any(|n| n.eq_ignore_ascii_case(&player_name)) && names.len() < 16 {
                names.push(player_name.clone());
            }
            PlayerFingerprint {
                network,
                handshake,
                clock_skew: clock_skew.or(existing.clock_skew),
                input_signature: input_signature.or(existing.input_signature),
                identity: IdentityHints {
                    et_guid: guid.or(existing.identity.et_guid),
                    names,
                    auth_account: existing.identity.auth_account,
                },
                last_seen_epoch_secs: now_epoch_secs,
                ban_expires_epoch_secs: existing.ban_expires_epoch_secs,
                evidence_clip_id: existing.evidence_clip_id,
            }
        } else {
            PlayerFingerprint {
                network,
                handshake,
                clock_skew,
                input_signature,
                identity: IdentityHints {
                    et_guid: guid,
                    names: vec![player_name.clone()],
                    auth_account: None,
                },
                last_seen_epoch_secs: now_epoch_secs,
                ban_expires_epoch_secs: None,
                evidence_clip_id: None,
            }
        };

        self.fingerprints.upsert(record_id, updated.clone());

        if allow_actions
            && let Some((matched_id, breakdown)) = self.fingerprints.find_best_match(
                &updated,
                &self.fingerprint_matcher,
                now_epoch_secs,
            )
        {
            match breakdown.action {
                FingerprintAction::AutoKick => {
                    tracing::warn!(
                        client_num = slot_idx,
                        matched_id,
                        score = breakdown.total_score,
                        "queuing AutoKick for active client matching banned fingerprint"
                    );
                    self.state
                        .pending_drops
                        .push((slot_idx, "Banned from server".to_owned()));
                }
                FingerprintAction::FlagForReview => {
                    let already_flagged = self
                        .admin_review
                        .flagged_players()
                        .iter()
                        .any(|e| e.client_num == slot_idx as i32);
                    if !already_flagged {
                        let note = format!(
                            "fingerprint {:?} match against {matched_id} (score {:.2})",
                            breakdown.confidence, breakdown.total_score
                        );
                        let clip = self.demo_buffer.capture_clip(
                            slot_idx as i32,
                            self.state.world.map_name.clone(),
                            note.clone(),
                            DEFAULT_EVIDENCE_CLIP_WINDOW_MS,
                        );
                        let _ = self.admin_review.record_flag_with_clip(
                            slot_idx as i32,
                            player_name,
                            self.suspicion.score(slot_idx as i32),
                            note,
                            clip,
                        );
                    }
                }
                FingerprintAction::None => {}
            }
        }
    }

    fn persist_fingerprints(&mut self) {
        let Some(ref path) = self.fingerprint_store_path else {
            return;
        };
        let worker = self
            .fingerprint_persist_worker
            .get_or_insert_with(FingerprintPersistWorker::spawn);
        worker.enqueue(path.clone(), &self.fingerprints);
    }

    pub(crate) fn flush_fingerprint_persistence(&self) {
        if let Some(worker) = self.fingerprint_persist_worker.as_ref() {
            worker.flush();
        }
    }

    fn resolve_live_client_target(&self, token: &str) -> Option<(usize, String)> {
        let trimmed = token.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(slot_idx) = trimmed.parse::<usize>()
            && let Some(Some(client)) = self.state.clients.get(slot_idx)
            && ServerState::is_live_client_state(client.state)
        {
            return Some((slot_idx, client.name().to_owned()));
        }
        self.state
            .clients
            .iter()
            .enumerate()
            .find_map(|(idx, slot)| {
                let c = slot.as_ref()?;
                (ServerState::is_live_client_state(c.state)
                    && c.name().eq_ignore_ascii_case(trimmed))
                .then(|| (idx, c.name().to_owned()))
            })
    }

    fn pop_tx_buf(&mut self) -> Vec<u8> {
        let mut buf = self
            .tx_pool
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(MAX_PACKETLEN + 64));
        buf.clear();
        buf
    }

    fn recycle_tx_buf(&mut self, mut buf: Vec<u8>) {
        buf.clear();
        if self.tx_pool.len() < MAX_BATCH_SIZE * 2 {
            self.tx_pool.push(buf);
        }
    }

    fn flush_tx_batch(&mut self) {
        if self.tx_batch.is_empty() {
            return;
        }
        let _ = self.transport.send_batch(&self.tx_batch);
        for (mut buf, _) in self.tx_batch.drain(..) {
            buf.clear();
            if self.tx_pool.len() < MAX_BATCH_SIZE * 2 {
                self.tx_pool.push(buf);
            }
        }
    }

    fn count_human_teams(&self) -> (usize, usize) {
        if !self.game_initialized {
            return (0, 0);
        }
        let mut axis = 0usize;
        let mut allies = 0usize;
        for (slot_idx, slot) in self.state.clients.iter().enumerate() {
            let Some(client) = slot.as_ref() else {
                continue;
            };
            if client.is_bot || !ServerState::is_live_client_state(client.state) {
                continue;
            }
            let ps = self.hosts.active().client_player_state(slot_idx as i32);
            match team_from_player_state(&ps) {
                EntityTeam::Axis => axis += 1,
                EntityTeam::Allies => allies += 1,
                EntityTeam::Neutral => {}
            }
        }
        (axis, allies)
    }

    fn spawn_bot_slot(&mut self, spawned: SpawnedBotSlot, now: Instant) -> Result<(), String> {
        let slot_idx = spawned.client_num;
        if slot_idx >= self.state.clients.len() {
            self.bot_runtime.on_bot_removed(slot_idx);
            return Err(format!("bot slot {slot_idx} out of range"));
        }
        let mut client = ServerClient::new_bot(slot_idx, spawned.userinfo, now);
        client.update_profile_for_mode(self.state.mode);
        client
            .timing_guard
            .reset_for_active(self.state.level_time_ms);
        self.state.set_client_slot(slot_idx, client);
        self.bot_runtime.on_bot_added(slot_idx);

        if self.game_initialized {
            match self.hosts.active_mut().client_connect(
                slot_idx as i32,
                true,
                true,
                &mut self.state,
            ) {
                Ok(None) => {
                    self.seed_initial_territory_sync_for_client(slot_idx);
                    let _ = self
                        .hosts
                        .active_mut()
                        .client_begin(slot_idx as i32, &mut self.state);
                    self.sync_bot_team_and_class(slot_idx, now);
                }
                Ok(Some(reason)) => {
                    self.bot_runtime.on_bot_removed(slot_idx);
                    self.state.remove_client_slot(slot_idx);
                    return Err(reason);
                }
                Err(err) => {
                    self.bot_runtime.on_bot_removed(slot_idx);
                    self.state.remove_client_slot(slot_idx);
                    return Err(err.to_string());
                }
            }
        }
        Ok(())
    }

    fn sync_bot_team_and_class(&mut self, slot_idx: usize, now: Instant) {
        let Some((team, class)) = self.bot_runtime.manager.agent_mut(slot_idx).map(|agent| {
            agent.team_class_synced = true;
            (agent.team, agent.class)
        }) else {
            return;
        };
        let team_cmd = format!("team {}", team.et_team_cmd_arg());
        let class_cmd = format!("class {}", class.et_class_cmd_arg());
        self.execute_client_command(slot_idx, &team_cmd, false, now);
        self.execute_client_command(slot_idx, &class_cmd, false, now);
    }

    fn collect_bot_player_observations(&mut self) -> Vec<BotPlayerObservation> {
        let mut out = Vec::with_capacity(self.state.active_client_count());
        let mut score_changed = false;
        for (slot_idx, slot) in self.state.clients.iter_mut().enumerate() {
            let Some(client) = slot.as_mut() else {
                continue;
            };
            if !ServerState::is_live_client_state(client.state) {
                continue;
            }
            let is_bot = client.is_bot;
            let cid = slot_idx as i32;
            let ps = self.hosts.active().client_player_state(cid);
            if is_bot {
                let score = i32::from(ps.persistant[0]);
                if client.score != score {
                    client.score = score;
                    score_changed = true;
                }
            }
            let seat = self.hosts.active().bot_player_seat(cid);
            out.push(BotPlayerObservation::from_player_state(
                slot_idx,
                is_bot,
                ps,
                seat,
                self.state.world.collision(),
            ));
        }
        if score_changed {
            self.state.invalidate_oob_cache();
        }
        out
    }

    fn reconcile_bot_quota(&mut self, now: Instant) {
        let enabled = self.bot_runtime.manager.config.enable;
        let fill_mode = self.bot_runtime.fill_mode;
        let configured_min = self.bot_runtime.manager.config.min_players;
        if enabled && (fill_mode == BotFillMode::Off || configured_min == 0) {
            return;
        }
        let max_clients = self.state.effective_max_clients();
        let occupied: Vec<bool> = (0..max_clients)
            .map(|i| {
                self.state
                    .clients
                    .get(i)
                    .and_then(Option::as_ref)
                    .is_some_and(|c| c.state != ClientSlotState::Free)
            })
            .collect();
        let (human_axis, human_allies) = self.count_human_teams();
        let total_humans = self.state.human_client_count();

        if enabled && fill_mode == BotFillMode::Fixed {
            self.bot_runtime.manager.config.min_players =
                total_humans.saturating_add(configured_min);
        }
        let res = self.bot_runtime.manager.reconcile_quota(
            max_clients,
            human_axis,
            human_allies,
            &occupied,
            false,
        );
        self.bot_runtime.manager.config.min_players = configured_min;

        for slot in res.kicked {
            let _ = self.drop_client_slot(slot, "Bot quota rebalance", now);
        }
        for (slot, _) in res.team_changed {
            self.sync_bot_team_and_class(slot, now);
        }
        if !res.added.is_empty() {
            let mut players = self.collect_bot_player_observations();
            let has_vehicles = !self
                .hosts
                .active()
                .bot_vehicle_snapshots(&|_| false)
                .is_empty();
            for mut spawned in res.added {
                let (balanced_class, _, _) = self.bot_runtime.select_balanced_class_and_loadout(
                    spawned.team,
                    &players,
                    has_vehicles,
                );
                if let Some(agent) = self.bot_runtime.manager.agent_mut(spawned.client_num) {
                    agent.class = balanced_class;
                }
                spawned.class = balanced_class;
                spawned.userinfo = build_bot_userinfo(&spawned.name, spawned.team, balanced_class);
                let slot_idx = spawned.client_num;
                if self.spawn_bot_slot(spawned, now).is_ok() {
                    let ps = self.hosts.active().client_player_state(slot_idx as i32);
                    let seat = self.hosts.active().bot_player_seat(slot_idx as i32);
                    players.push(BotPlayerObservation::from_player_state(
                        slot_idx,
                        true,
                        ps,
                        seat,
                        self.state.world.collision(),
                    ));
                }
            }
        }
    }

    fn tick_bots(&mut self, dt_ms: i32, now: Instant) {
        if !self.game_initialized {
            return;
        }
        let intermission = self.territory_intermission
            || self
                .state
                .world
                .configstrings()
                .get(&CS_INTERMISSION)
                .is_some_and(|v| !v.is_empty() && v != "0");
        let gamestate = self.state.cvars.get_i32("gamestate").unwrap_or(0);
        let phase = if intermission {
            BotMatchPhase::Intermission
        } else if gamestate == 1 || gamestate == 2 || gamestate == 4 {
            BotMatchPhase::Warmup
        } else {
            BotMatchPhase::Active
        };
        self.bot_runtime.manager.set_match_phase(phase);

        let due_quota = self.bot_runtime.quota_dirty
            || self
                .state
                .level_time_ms
                .saturating_sub(self.bot_runtime.last_quota_check_ms)
                >= 1_000;
        if due_quota {
            self.bot_runtime.last_quota_check_ms = self.state.level_time_ms;
            self.bot_runtime.quota_dirty = false;
            self.reconcile_bot_quota(now);
        }

        if self.bot_runtime.manager.bot_count() == 0 {
            return;
        }

        let players = self.collect_bot_player_observations();
        let vehicles = {
            let clients = &self.state.clients;
            self.hosts.active().bot_vehicle_snapshots(&|cid| {
                usize::try_from(cid)
                    .ok()
                    .and_then(|s| clients.get(s))
                    .and_then(Option::as_ref)
                    .is_some_and(|c| !c.is_bot && ServerState::is_live_client_state(c.state))
            })
        };
        let smoke_clouds = self.hosts.active().bot_smoke_clouds();
        let hazards = self.hosts.active().bot_world_hazards();
        let pickups = self.hosts.active().bot_world_pickups();
        let armed_dynamite = self.hosts.active().bot_armed_dynamite();
        let map_objectives = self.hosts.active().bot_map_objectives();
        let team_landmines = (
            self.hosts
                .active()
                .bot_team_active_landmines(EntityTeam::Axis),
            self.hosts
                .active()
                .bot_team_active_landmines(EntityTeam::Allies),
        );
        let friendly_fire = self.state.cvars.get_i32("g_friendlyFire").unwrap_or(1) != 0;
        let sv_fps = self.state.config.sv_fps.max(1);
        let human_count = self.state.human_client_count();

        let batch = {
            let ctx = BotWorldContext {
                tick: self.frame_count,
                level_time_ms: self.state.level_time_ms,
                dt_ms: dt_ms.max(1) as u32,
                sv_fps,
                human_count,
                friendly_fire,
                world: self.state.world.collision(),
                navmesh: self.state.world.navmesh(),
                players: &players,
                vehicles: &vehicles,
                smoke_clouds: &smoke_clouds,
                hazards: &hazards,
                pickups: &pickups,
                armed_dynamite: &armed_dynamite,
                team_landmines,
                map_objectives: &map_objectives,
            };
            self.bot_runtime
                .step_tick(&ctx, self.territory_engine.as_mut())
        };

        if batch.fireteams_changed {
            self.publish_fireteam_configstrings();
        }

        for action in batch.actions {
            let slot_idx = action.slot_idx;
            let is_live_bot = self
                .state
                .clients
                .get(slot_idx)
                .and_then(Option::as_ref)
                .is_some_and(|c| c.is_bot && ServerState::is_live_client_state(c.state));
            if !is_live_bot {
                continue;
            }
            for cmd_str in &action.client_commands {
                self.execute_client_command(slot_idx, cmd_str, false, now);
            }
            let still_live_bot = self
                .state
                .clients
                .get_mut(slot_idx)
                .and_then(Option::as_mut)
                .is_some_and(|client| {
                    if !client.is_bot || !ServerState::is_live_client_state(client.state) {
                        return false;
                    }
                    client.last_usercmd = action.cmd;
                    client.last_raw_usercmd_time = action.cmd.server_time;
                    true
                });
            if !still_live_bot {
                continue;
            }
            if self.territory_engine.is_some() {
                self.territory_last_input
                    .insert(slot_idx, (action.cmd.server_time, action.cmd.angles));
            }
            let _ = self
                .hosts
                .active_mut()
                .client_think(slot_idx as i32, &mut self.state);
        }
    }

    fn format_bot_status(&self) -> String {
        let cfg = &self.bot_runtime.manager.config;
        let (bot_ax, bot_al) = self.bot_runtime.manager.team_counts();
        let nav_str = self.state.world.navmesh().map_or_else(
            || "none".to_owned(),
            |nav| format!("{} polys", nav.total_polys()),
        );
        let mode_str = if self.territory_engine.is_some() {
            "territory".to_owned()
        } else if let Some(goals) = self.bot_runtime.classic_goals.as_ref() {
            format!(
                "classic({:?}, {} goals)",
                self.bot_runtime.classic_mode,
                goals.goals.len()
            )
        } else {
            "none".to_owned()
        };
        let mut out = format!(
            "bots: total={} (axis={} allies={}) humans={} enable={} fill={} min={} max={} \
             skill={} sleep_when_empty={} nav={} ai_mode={}\n{}\n",
            self.bot_runtime.manager.bot_count(),
            bot_ax,
            bot_al,
            self.state.human_client_count(),
            u8::from(cfg.enable),
            self.bot_runtime.fill_mode.as_str(),
            cfg.min_players,
            cfg.max_bots,
            cfg.difficulty.as_i32(),
            u8::from(self.bot_runtime.scheduler.config.sleep_when_empty),
            nav_str,
            mode_str,
            self.bot_runtime.scheduler.telemetry().summary_line(),
        );
        for agent in self.bot_runtime.manager.agents() {
            let team_label = format!("{:?}", agent.team);
            let class_label = format!("{:?}", agent.class);
            let _ = writeln!(
                out,
                "  slot={:<3} {:<18} team={:<6} class={:<9} vital={:?}",
                agent.client_num, agent.name, team_label, class_label, agent.vital
            );
        }
        out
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
    if world.num_clusters() == 0 && view_area < 0 {
        return true;
    }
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
    } else if name.eq_ignore_ascii_case("sv_quicDownload") {
        config.sv_quic_download = value.trim() != "0";
    } else if name.eq_ignore_ascii_case("sv_dlRate") {
        if let Ok(rate) = value.trim().parse::<u32>() {
            config.sv_dl_rate = rate;
        }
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
    } else if name.eq_ignore_ascii_case(SV_MIN_VIEW_DIST_KEY) {
        if value.trim().is_empty() {
            config.sv_min_view_dist = 0.0;
        } else if let Ok(dist) = value.trim().parse::<f32>() {
            config.sv_min_view_dist = normalize_server_view_dist(dist);
        }
    } else if name.eq_ignore_ascii_case(SV_FOG_DIST_KEY) {
        if value.trim().is_empty() {
            config.sv_fog_dist = 0.0;
        } else if let Ok(dist) = value.trim().parse::<f32>() {
            config.sv_fog_dist = normalize_server_fog_dist(dist);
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
        "sv_dlRate",
        &config.sv_dl_rate.to_string(),
        CvarFlags::SERVERINFO | CvarFlags::ARCHIVE,
    );
    let _ = cvars.register(
        "sv_quicDownload",
        if config.sv_quic_download { "1" } else { "0" },
        CvarFlags::ARCHIVE,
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
    let _ = cvars.register("sv_demoRecord", "1", CvarFlags::ARCHIVE);
    let _ = cvars.register(
        "sv_demoMaxMiB",
        &(DEFAULT_DEMO_BUFFER_MAX_BYTES / (1024 * 1024)).to_string(),
        CvarFlags::ARCHIVE,
    );
    let _ = cvars.register("sv_fingerprintEnabled", "1", CvarFlags::ARCHIVE);
    let _ = cvars.register("sv_fingerprintAutoKick", "0", CvarFlags::ARCHIVE);
    let master_slots = config.effective_master_slots();
    for (idx, slot) in master_slots.iter().enumerate() {
        let name = format!("sv_master{}", idx + 1);
        let val = slot.as_deref().unwrap_or("");
        let _ = cvars.register(&name, val, CvarFlags::ARCHIVE);
    }
    let min_view_str = config
        .effective_sv_min_view_dist()
        .map_or_else(|| "0".to_owned(), |d| d.to_string());
    let _ = cvars.register(SV_MIN_VIEW_DIST_KEY, &min_view_str, CvarFlags::SYSTEMINFO);
    let fog_dist_str = config
        .effective_sv_fog_dist()
        .map_or_else(|| "0".to_owned(), |d| d.to_string());
    let _ = cvars.register(SV_FOG_DIST_KEY, &fog_dist_str, CvarFlags::SYSTEMINFO);
    // ET:Legacy `vm_ext.h` extension discovery sentinel (#68).
    let _ = cvars.register(
        "//trap_GetValue",
        &game_import::TRAP_GETVALUE.to_string(),
        CvarFlags::ROM | CvarFlags::NOTABCOMPLETE,
    );
}

fn team_from_player_state(ps: &PlayerState) -> EntityTeam {
    match ps.persistant[PERS_TEAM] {
        1 => EntityTeam::Axis,
        2 => EntityTeam::Allies,
        _ => EntityTeam::Neutral,
    }
}

fn is_player_alive_for_territory(ps: &PlayerState) -> bool {
    let pm_flags = PmFlags::from_bits_truncate(ps.pm_flags as u32);
    ps.stats[STAT_HEALTH] > 0
        && ps.pm_type == PmType::Normal as i32
        && !pm_flags.contains(PmFlags::LIMBO)
}

fn is_player_spectator(ps: &PlayerState) -> bool {
    let pm_flags = PmFlags::from_bits_truncate(ps.pm_flags as u32);
    team_from_player_state(ps) == EntityTeam::Neutral
        || ps.pm_type == PmType::Spectator as i32
        || pm_flags.contains(PmFlags::FOLLOW)
}

const fn territory_team_label(team: EntityTeam) -> &'static str {
    match team {
        EntityTeam::Axis => "Axis",
        EntityTeam::Allies => "Allies",
        EntityTeam::Neutral => "Neutral",
    }
}

fn sanitize_territory_text(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .map(|c| if c == '"' { '\'' } else { c })
        .take(128)
        .collect()
}

fn resolve_fireteam_for_team(
    fireteams: &crate::territory::ExpandedFireteamManager,
    team: EntityTeam,
    token: &str,
    client_hint: Option<i32>,
) -> Option<(u16, String, bool)> {
    let total_slots = MAX_NATIVE_FIRETEAMS_PER_TEAM * 2;
    for id in 0..total_slots {
        if let Some(ft) = fireteams.get(id as u16)
            && ft.team == team
            && ft.name.eq_ignore_ascii_case(token)
        {
            return Some((ft.id, ft.name.clone(), ft.private));
        }
    }
    if let Ok(num) = token.parse::<u16>() {
        if let Some(ft) = fireteams.get(num)
            && ft.team == team
        {
            return Some((ft.id, ft.name.clone(), ft.private));
        }
        if let Some(zero_based) = num.checked_sub(1)
            && let Some(ft) = fireteams.get(zero_based)
            && ft.team == team
        {
            return Some((ft.id, ft.name.clone(), ft.private));
        }
    }
    if let Some(target_cid) = client_hint
        && let Some(ft) = fireteams.fireteam_of(target_cid)
        && ft.team == team
    {
        return Some((ft.id, ft.name.clone(), ft.private));
    }
    None
}

fn current_unix_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn is_valid_oob_challenge(ch: &str) -> bool {
    !ch.is_empty()
        && ch.len() <= 128
        && !ch
            .bytes()
            .any(|b| matches!(b, b'\\' | b'"' | b';' | b'\r' | b'\n' | 0))
}

fn truncate_oob_infostring(buf: &mut Vec<u8>, start: usize, max_len: usize) {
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

fn bsp_entity_lump_slice(raw_bytes: &[u8]) -> Option<&[u8]> {
    if raw_bytes.len() < 16 || &raw_bytes[0..4] != b"IBSP" {
        return None;
    }
    let off = usize::try_from(i32::from_le_bytes(raw_bytes[8..12].try_into().ok()?)).ok()?;
    let len = usize::try_from(i32::from_le_bytes(raw_bytes[12..16].try_into().ok()?)).ok()?;
    let end = off.checked_add(len)?;
    raw_bytes.get(off..end)
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};

    use etgold_net::{
        ClientEvent, ConnectionState, ETGOLD_USERINFO_KEY, EntityState, MAX_RELIABLE_COMMANDS,
        NetClient, NetClientConfig, OobPacket, PlayerState, ServerPrint, build_connect_packet,
        build_getchallenge, build_getinfo, build_getstatus, build_rcon, format_etgold_userinfo,
        parse_challenge_response, parse_info_response, parse_oob_packet, parse_status_response,
    };

    use super::*;
    use crate::challenge::CHALLENGE_MIN_INTERVAL;
    use crate::config::DEFAULT_ETGOLD_REQUIRED_MESSAGE;
    use crate::game_abi::HostCombatEvent;
    use crate::interest::TrackedEntity;
    use crate::territory::GT_WOLF_TERRITORY;
    use crate::vehicles::{VehicleSoundEvent, VehicleSoundKind};

    fn native_etgold_userinfo() -> String {
        format_etgold_userinfo(
            ETGOLD_CLIENT_VERSION,
            EtGoldCapabilities::CLIENT_CAPABILITIES | EtGoldCapabilities::NATIVE_PROTOCOL,
        )
    }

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
            .set(ETGOLD_USERINFO_KEY, &native_etgold_userinfo())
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

        // 5. ETGold client lacking `NATIVE_PROTOCOL` capability is rejected with `[err_dialog]`
        //    (#70).
        let t_nocap = now + CHALLENGE_MIN_INTERVAL;
        raw_client
            .send_to(&build_getchallenge(), server_addr)
            .unwrap();
        server.tick(50, t_nocap).unwrap();
        let (len, _) = raw_client
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("nocap challengeResponse");
        let nocap_challenge = parse_challenge_response(&buf[..len]).unwrap().challenge;
        let mut nocap_info = etgold_info.clone();
        nocap_info
            .set("challenge", &nocap_challenge.to_string())
            .unwrap();
        nocap_info
            .set(
                ETGOLD_USERINFO_KEY,
                &format_etgold_userinfo(ETGOLD_CLIENT_VERSION, EtGoldCapabilities::ETGFX),
            )
            .unwrap();
        raw_client
            .send_to(&build_connect_packet(&nocap_info).unwrap(), server_addr)
            .unwrap();
        server.tick(50, t_nocap).unwrap();
        let (len, _) = raw_client
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("nocap [err_dialog]");
        let nocap_oob = parse_oob_packet(&buf[..len], server_addr, 0).unwrap();
        assert!(matches!(
            nocap_oob,
            OobPacket::Print(ref s) if s.starts_with("[err_dialog]")
        ));
        assert_eq!(server.active_client_count(), 0);

        // 6. Request a fresh challenge and connect WITH `etgold` + `NATIVE_PROTOCOL` -> accepted.
        let t_fresh = t_nocap + CHALLENGE_MIN_INTERVAL;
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
        assert_eq!(
            server.state.clients[0].as_ref().unwrap().profile,
            ProtocolProfile::EtGoldNative
        );
    }

    #[test]
    fn classic_to_native_map_change_disconnects_legacy_clients_only() {
        let mut server = DedicatedServer::bind(test_server_config()).expect("bind");
        let classic = MapDescriptor::classic("oasis");
        server
            .load_map_with_world(&classic, Box::new(IbspCollisionWorld::empty()))
            .unwrap();

        // Connect a legacy client (no `etgold` key) and a Native-capable ETGold client.
        let mut legacy_cfg = NetClientConfig::default();
        legacy_cfg.userinfo.remove(ETGOLD_USERINFO_KEY);
        legacy_cfg.userinfo.set("name", "LegacyUser").unwrap();
        let mut legacy = NetClient::bind_ephemeral(legacy_cfg).unwrap();
        legacy.connect(server.local_addr()).unwrap();

        let mut etgold_cfg = NetClientConfig::default();
        etgold_cfg
            .userinfo
            .set(ETGOLD_USERINFO_KEY, &native_etgold_userinfo())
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
        assert_eq!(
            server.state.build_systeminfo().get(ETGOLD_PROFILE_KEY),
            Some("native")
        );
        let surviving = server
            .state
            .clients
            .iter()
            .flatten()
            .find(|c| ServerState::is_live_client_state(c.state))
            .expect("surviving ETGold client");
        assert_eq!(surviving.profile, ProtocolProfile::EtGoldNative);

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
    fn donedl_gamestate_is_deferred_not_dropped() {
        let mut server = DedicatedServer::bind(test_server_config()).expect("bind");
        server
            .load_map_with_world(
                &MapDescriptor::classic("oasis"),
                Box::new(IbspCollisionWorld::empty()),
            )
            .unwrap();
        let t0 = Instant::now();
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40003);
        let mut c = ServerClient::new_connected(0, addr, 2225, 1237, InfoString::new(), t0);
        c.state = ClientSlotState::Primed;
        c.mark_gamestate_sent(1, t0);
        server.state.clients[0] = Some(c);
        fn client(server: &DedicatedServer) -> &ServerClient {
            server.state.clients[0].as_ref().unwrap()
        }

        // A fragmented snapshot is still being paced out when `donedl` arrives.
        let t1 = t0 + GAMESTATE_RESEND_INTERVAL * 5;
        server.state.clients[0]
            .as_mut()
            .unwrap()
            .netchan
            .unsent_fragments = true;
        server.execute_client_command(0, "donedl", false, t1);
        assert!(
            client(&server).gamestate_requested,
            "donedl must not be dropped"
        );
        assert_eq!(client(&server).last_gamestate_sent_at, Some(t0));

        // Fragments drained: the next frame answers it.
        server.state.clients[0]
            .as_mut()
            .unwrap()
            .netchan
            .unsent_fragments = false;
        server.send_client_messages(t1);
        assert!(!client(&server).gamestate_requested);
        assert_eq!(client(&server).last_gamestate_sent_at, Some(t1));

        // A repeat within the resend interval waits, and holds back snapshots until it is sent.
        server.state.clients[0]
            .as_mut()
            .unwrap()
            .netchan
            .unsent_fragments = false;
        server.execute_client_command(0, "donedl", false, t1);
        assert!(client(&server).gamestate_requested);
        let seq = client(&server).netchan.outgoing_sequence;
        server.send_client_messages(t1);
        assert_eq!(
            client(&server).netchan.outgoing_sequence,
            seq,
            "no snapshot may go out ahead of the requested gamestate"
        );
        let t2 = t1 + GAMESTATE_RESEND_INTERVAL;
        server.state.clients[0]
            .as_mut()
            .unwrap()
            .netchan
            .unsent_fragments = false;
        server.send_client_messages(t2);
        assert!(!client(&server).gamestate_requested);
        assert_eq!(client(&server).last_gamestate_sent_at, Some(t2));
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
    fn udp_download_streams_a_full_window_per_frame_paced_by_sv_dl_rate() {
        let root =
            std::env::temp_dir().join(format!("etgold-server-udpdl-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let pk3_path = root.join("etmain/custom.pk3");
        fs::create_dir_all(pk3_path.parent().unwrap()).unwrap();
        // Pseudo-random bytes, like deflated `.pk3` data (~9 Huffman bits per byte, so a 1 KiB
        // block stays one unfragmented datagram).
        let mut seed = 0x9E37_79B9_7F4A_7C15u64;
        let payload: Vec<u8> = (0..crate::pure::MAX_DOWNLOAD_BLOCK_SIZE * MAX_DOWNLOAD_WINDOW * 2)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed >> 56) as u8
            })
            .collect();
        fs::write(&pk3_path, payload).unwrap();

        let mut cfg = test_server_config();
        cfg.sv_allow_download = true;
        cfg.sv_dl_rate = 0;
        let mut server = DedicatedServer::bind(cfg).expect("bind");
        server
            .load_map_with_world(
                &MapDescriptor::classic("oasis"),
                Box::new(IbspCollisionWorld::empty()),
            )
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

        let peer = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        peer.set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let drain = || {
            let mut buf = [0u8; MAX_PACKETLEN * 2];
            let mut datagrams = 0;
            while peer.recv(&mut buf).is_ok() {
                datagrams += 1;
            }
            datagrams
        };

        let now = Instant::now();
        let mut client = ServerClient::new_connected(
            0,
            peer.local_addr().unwrap(),
            2222,
            1234,
            InfoString::new(),
            now,
        );
        client.state = ClientSlotState::Primed;
        server.state.clients[0] = Some(client);
        server.execute_client_command(0, "download etmain/custom.pk3", false, now);

        // Unlimited `sv_dlRate`: the whole window goes out in one frame, with no snapshot.
        server.send_client_messages(now);
        assert_eq!(drain(), MAX_DOWNLOAD_WINDOW);
        // Window full: nothing more until blocks are acknowledged.
        server.send_client_messages(now);
        assert_eq!(drain(), 0);
        for block in 0..10 {
            server.execute_client_command(0, &format!("nextdl {block}"), false, now);
        }
        server.send_client_messages(now);
        assert_eq!(drain(), 10);

        // `sv_dlRate 100` (KB/s): a 50 ms frame carries about 5 KiB of 1 KiB blocks.
        server.state.config.sv_dl_rate = 100;
        for block in 10..40 {
            server.execute_client_command(0, &format!("nextdl {block}"), false, now);
        }
        server.send_client_messages(now);
        assert_eq!(drain(), 0, "no allowance earned yet");
        server.send_client_messages(now + Duration::from_millis(50));
        let paced = drain();
        assert!((3..=6).contains(&paced), "sent {paced} blocks in 50 ms");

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

    #[test]
    fn native_profile_min_version_gate_and_reversion_to_classic() {
        let mut cfg = test_server_config();
        cfg.max_clients = 128;
        cfg.etgold_min_version = etgold_net::parse_semver("9.0.0");
        let mut server = DedicatedServer::bind(cfg).expect("bind");
        let native = MapDescriptor::native_world("tank_arena");
        server
            .load_map_with_world(&native, Box::new(IbspCollisionWorld::empty()))
            .unwrap();
        assert_eq!(
            server.state.build_systeminfo().get(ETGOLD_PROFILE_KEY),
            Some("native")
        );

        let raw = UdpTransport::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            UdpTransportConfig::default(),
        )
        .unwrap();
        let addr = server.local_addr();
        let now = Instant::now();
        let mut buf = [0u8; 4096];

        // Client below `etgold_min_version` is rejected with `[err_dialog]` (#70).
        raw.send_to(&build_getchallenge(), addr).unwrap();
        server.tick(50, now).unwrap();
        let (len, _) = raw
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("challenge");
        let ch1 = parse_challenge_response(&buf[..len]).unwrap().challenge;
        let mut old_info = InfoString::new();
        old_info.set("protocol", "84").unwrap();
        old_info.set("qport", "5101").unwrap();
        old_info.set("challenge", &ch1.to_string()).unwrap();
        old_info.set("name", "OldClient").unwrap();
        old_info
            .set(ETGOLD_USERINFO_KEY, &native_etgold_userinfo())
            .unwrap();
        raw.send_to(&build_connect_packet(&old_info).unwrap(), addr)
            .unwrap();
        server.tick(50, now).unwrap();
        let (len, _) = raw
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("old version rejection");
        let oob = parse_oob_packet(&buf[..len], addr, 0).unwrap();
        assert!(matches!(
            oob,
            OobPacket::Print(ref s) if s.starts_with("[err_dialog]") && s.contains("9.0.0")
        ));
        assert_eq!(server.active_client_count(), 0);

        // Client meeting `etgold_min_version` + `NATIVE_PROTOCOL` connects with `EtGoldNative`.
        let t2 = now + CHALLENGE_MIN_INTERVAL;
        raw.send_to(&build_getchallenge(), addr).unwrap();
        server.tick(50, t2).unwrap();
        let (len, _) = raw
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("challenge 2");
        let ch2 = parse_challenge_response(&buf[..len]).unwrap().challenge;
        let mut ok_info = old_info;
        ok_info.set("challenge", &ch2.to_string()).unwrap();
        ok_info
            .set(
                ETGOLD_USERINFO_KEY,
                &format_etgold_userinfo(
                    "9.0.0",
                    EtGoldCapabilities::CLIENT_CAPABILITIES | EtGoldCapabilities::NATIVE_PROTOCOL,
                ),
            )
            .unwrap();
        raw.send_to(&build_connect_packet(&ok_info).unwrap(), addr)
            .unwrap();
        server.tick(50, t2).unwrap();
        let (len, _) = raw
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("connectResponse");
        assert_eq!(
            parse_oob_packet(&buf[..len], addr, 0).unwrap(),
            OobPacket::ConnectResponse
        );
        assert_eq!(
            server.state.clients[0].as_ref().unwrap().profile,
            ProtocolProfile::EtGoldNative
        );

        // Native -> Classic transition restores `EtLegacy` and clears `etgold_profile` (#70).
        let classic = MapDescriptor::classic("oasis");
        server
            .load_map_with_world(&classic, Box::new(IbspCollisionWorld::empty()))
            .unwrap();
        assert_eq!(server.mode(), EtGoldServerMode::Classic);
        assert_eq!(
            server.state.build_systeminfo().get(ETGOLD_PROFILE_KEY),
            None
        );
        assert_eq!(
            server.state.clients[0].as_ref().unwrap().profile,
            ProtocolProfile::EtLegacy
        );
    }

    struct MockNativeInterestHost {
        tracked: Vec<TrackedEntity>,
        sounds: Vec<VehicleSoundEvent>,
        combat: Vec<HostCombatEvent>,
        observer_ps: PlayerState,
    }

    impl GameHost for MockNativeInterestHost {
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
            _engine: &mut dyn GameEngineBridge,
        ) -> Result<bool, ServerError> {
            Ok(false)
        }
        fn client_player_state(&self, client_num: i32) -> PlayerState {
            let mut ps = self.observer_ps.clone();
            ps.client_num = client_num;
            ps.persistant[PERS_TEAM] = if client_num == 0 { 1 } else { 2 };
            ps
        }
        fn snapshot_entities(&self) -> Vec<EntityState> {
            self.tracked.iter().map(|t| t.state).collect()
        }
        fn tracked_entities(&self) -> Vec<TrackedEntity> {
            self.tracked.clone()
        }
        fn last_sound_events(&self) -> Vec<VehicleSoundEvent> {
            self.sounds.clone()
        }
        fn drain_combat_events(&mut self) -> Vec<HostCombatEvent> {
            std::mem::take(&mut self.combat)
        }
    }

    #[test]
    fn native_interest_engine_los_occlusion_carry_forward_and_sound_routing() {
        use etgold_bsp::{EgwBrushPlane, EgwCollisionBrush};
        use etgold_physics::CONTENTS_SOLID;

        let mut manifest = EgwManifest::parse(concat!(
            "version = 1\n",
            "name = \"wall_test\"\n",
            "world_mins = [-2048.0, -2048.0, -512.0]\n",
            "world_maxs = [2048.0, 2048.0, 1024.0]\n",
        ))
        .expect("parse manifest");
        // Solid wall across X = [180..220], Y = [-512..512], Z = [-128..512].
        let mins = [180.0, -512.0, -128.0];
        let maxs = [220.0, 512.0, 512.0];
        manifest.collision_brushes.push(EgwCollisionBrush {
            mins,
            maxs,
            contents: CONTENTS_SOLID,
            planes: vec![
                EgwBrushPlane {
                    normal: [1.0, 0.0, 0.0],
                    dist: maxs[0],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [-1.0, 0.0, 0.0],
                    dist: -mins[0],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, 1.0, 0.0],
                    dist: maxs[1],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, -1.0, 0.0],
                    dist: -mins[1],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, 0.0, 1.0],
                    dist: maxs[2],
                    surface_flags: 0,
                },
                EgwBrushPlane {
                    normal: [0.0, 0.0, -1.0],
                    dist: -mins[2],
                    surface_flags: 0,
                },
            ],
        });
        let world = EgwCollisionWorld::from_manifest(&manifest, Vec::new());

        let mut obs_ps = PlayerState {
            client_num: 0,
            origin: Vec3::new(0.0, 0.0, 24.0),
            viewheight: 48,
            ..PlayerState::default()
        };
        obs_ps.persistant[PERS_TEAM] = 1; // Axis

        let mut visible_enemy = EntityState {
            number: 1,
            ..EntityState::default()
        };
        visible_enemy.pos.tr_base = Vec3::new(96.0, 0.0, 24.0);

        let mut hidden_enemy = EntityState {
            number: 2,
            ..EntityState::default()
        };
        hidden_enemy.pos.tr_base = Vec3::new(360.0, 0.0, 24.0);

        let mut visible_veh = EntityState {
            number: 200,
            ..EntityState::default()
        };
        visible_veh.pos.tr_base = Vec3::new(80.0, 33.0, 12.0);

        let host = MockNativeInterestHost {
            tracked: vec![
                TrackedEntity::new(
                    visible_enemy,
                    EntityTeam::Allies,
                    true,
                    Vec3::new(-18.0, -18.0, -24.0),
                    Vec3::new(18.0, 18.0, 48.0),
                ),
                TrackedEntity::new(
                    hidden_enemy,
                    EntityTeam::Allies,
                    true,
                    Vec3::new(-18.0, -18.0, -24.0),
                    Vec3::new(18.0, 18.0, 48.0),
                ),
                TrackedEntity::new(
                    visible_veh,
                    EntityTeam::Neutral,
                    false,
                    Vec3::new(-40.0, -40.0, -20.0),
                    Vec3::new(40.0, 40.0, 40.0),
                )
                .with_vehicle(Vec::new()),
            ],
            sounds: vec![
                VehicleSoundEvent {
                    vehicle_entity_num: 200,
                    kind: VehicleSoundKind::Engine,
                    origin: Vec3::new(80.0, 33.0, 12.0),
                    server_time_ms: 400,
                },
                VehicleSoundEvent {
                    vehicle_entity_num: 201,
                    kind: VehicleSoundKind::MainCannonFire,
                    origin: Vec3::new(355.0, 17.0, 19.0),
                    server_time_ms: 400,
                },
            ],
            combat: Vec::new(),
            observer_ps: obs_ps,
        };

        let mut server = DedicatedServer::bind_with_hosts(
            test_server_config(),
            Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
            Box::new(host),
        )
        .expect("bind");
        let desc = MapDescriptor::native_world("wall_test");
        server
            .load_map_with_world(&desc, Box::new(world))
            .expect("load native map");

        let now = Instant::now();
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 41000);
        let mut uinfo = InfoString::new();
        uinfo.set("name", "Observer").unwrap();
        uinfo
            .set(ETGOLD_USERINFO_KEY, &native_etgold_userinfo())
            .unwrap();
        let mut client = ServerClient::new_connected(0, addr, 6100, 777, uinfo, now);
        client.update_profile_for_mode(EtGoldServerMode::Native);
        client.state = ClientSlotState::Active;
        client.pure_verified = true;
        server.state.set_client_slot(0, client);

        server.send_client_messages(now);

        let c0 = server.state.clients[0].as_ref().unwrap();
        assert_eq!(c0.interest_state.visible_enemies(), &[1]);
        assert!(
            !c0.interest_state.is_enemy_emitted(2),
            "enemy behind solid wall must be occluded"
        );
        let routed = server.last_routed_sounds(0);
        assert_eq!(routed.len(), 2);
        assert!(routed[0].in_line_of_sight);
        assert_eq!(routed[0].origin, Vec3::new(80.0, 33.0, 12.0));
        assert!(!routed[1].in_line_of_sight);
        assert_eq!(routed[1].origin, Vec3::new(384.0, 0.0, 0.0));
    }

    #[test]
    fn timing_guard_calibrates_on_primed_to_active_and_validates_classic_usercmds() {
        let mut server = DedicatedServer::bind(test_server_config()).expect("bind");
        let desc = MapDescriptor::classic("oasis");
        server
            .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
            .unwrap();
        // Simulate a server that has already been running for 120 seconds before a late joiner.
        server.state.level_time_ms = 120_000;

        let now = Instant::now();
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 42000);
        let mut uinfo = InfoString::new();
        uinfo.set("name", "LateJoiner").unwrap();
        let mut client = ServerClient::new_connected(0, addr, 6200, 888, uinfo, now);
        client.state = ClientSlotState::Primed;
        client.pure_verified = true;
        server.state.set_client_slot(0, client);

        // Calibrate on Primed -> Active and verify Classic usercmd validation runs (#72).
        let c = server.state.clients[0].as_mut().unwrap();
        c.timing_guard.reset_for_active(server.state.level_time_ms);
        let valid_cmd = UserCmd {
            server_time: 120_016,
            forward_move: 127,
            ..UserCmd::default()
        };
        assert!(matches!(
            c.timing_guard
                .validate_usercmd_classic(&valid_cmd, server.state.level_time_ms),
            CommandTimingVerdict::Accept { .. }
        ));
    }

    #[test]
    fn map_descriptor_autodetects_bsp_vehicle_spawn_into_native_mode() {
        let root =
            std::env::temp_dir().join(format!("etgold-server-bsp-veh-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let maps_dir = root.join("etmain/maps");
        fs::create_dir_all(&maps_dir).unwrap();

        // Build a minimal IBSP header with lump 0 pointing to an entity string containing
        // `vehicle_spawn` (#73).
        let entity_text = concat!(
            "{\n\"classname\" \"worldspawn\"\n}\n",
            "{\n\"classname\" \"vehicle_spawn\"\n\"vehicle_type\" \"panzer\"\n",
            "\"origin\" \"0 0 64\"\n}\n\0",
        )
        .as_bytes();
        let mut bsp = vec![0u8; 144];
        bsp[0..4].copy_from_slice(b"IBSP");
        bsp[4..8].copy_from_slice(&47i32.to_le_bytes());
        bsp[8..12].copy_from_slice(&(144i32).to_le_bytes());
        bsp[12..16].copy_from_slice(&(entity_text.len() as i32).to_le_bytes());
        bsp.extend_from_slice(entity_text);
        fs::write(maps_dir.join("panzer_bsp.bsp"), &bsp).unwrap();

        let mut cfg = test_server_config();
        cfg.fs_basepath = root.clone();
        cfg.fs_homepath = root.clone();
        let mut server = DedicatedServer::bind(cfg).expect("bind");

        let desc = server.map_descriptor("panzer_bsp");
        assert!(desc.uses_vehicles);
        assert_eq!(desc.required_mode(), EtGoldServerMode::Native);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn single_snapshot_demo_capture_map_clear_and_demo_cvars() {
        let mut server = DedicatedServer::bind(test_server_config()).expect("bind");
        let desc = MapDescriptor::classic("oasis");
        server
            .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
            .unwrap();

        let now = Instant::now();
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 43000);
        let mut uinfo = InfoString::new();
        uinfo.set("name", "DemoPlayer").unwrap();
        let mut client = ServerClient::new_connected(0, addr, 6300, 900, uinfo, now);
        client.state = ClientSlotState::Active;
        client.pure_verified = true;
        server.state.set_client_slot(0, client);

        server.tick(50, now).unwrap();
        assert_eq!(server.demo_buffer().len(), 1);

        // `sv_demoRecord 0` pauses recording; `sv_demoMaxMiB` updates budget (#77).
        let _ = server.execute_console_command("set sv_demoRecord 0; set sv_demoMaxMiB 16", now);
        assert!(!server.demo_buffer().is_enabled());
        assert_eq!(server.demo_buffer().max_bytes(), 16 * 1024 * 1024);
        server.tick(50, now + Duration::from_millis(50)).unwrap();
        assert_eq!(server.demo_buffer().len(), 1);

        // Map change clears the rolling demo buffer to prevent cross-map contamination (#77).
        let desc2 = MapDescriptor::classic("goldrush");
        server
            .load_map_with_world(&desc2, Box::new(IbspCollisionWorld::empty()))
            .unwrap();
        assert!(server.demo_buffer().is_empty());
    }

    #[test]
    fn o1_client_routing_cached_oob_replies_and_async_append_sync_flush() {
        let root =
            std::env::temp_dir().join(format!("etgold-server-p80-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let mut cfg = test_server_config();
        cfg.fs_homepath = root.clone();
        let mut server = DedicatedServer::bind(cfg).expect("bind");
        let desc = MapDescriptor::classic("oasis");
        server
            .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
            .unwrap();

        // 1. O(1) client index + incremental active_client_count (#80).
        let now = Instant::now();
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 44000);
        let mut uinfo = InfoString::new();
        uinfo.set("name", "IndexedPlayer").unwrap();
        let mut client = ServerClient::new_connected(0, addr, 6400, 901, uinfo, now);
        client.state = ClientSlotState::Active;
        server.state.set_client_slot(0, client);
        assert_eq!(server.state.lookup_client_slot(addr, 6400), Some(0));
        assert_eq!(server.active_client_count(), 1);

        // 2. Cached `getinfo` and `getstatus` replies stay <= MAX_PACKETLEN and refresh on change.
        let sock = UdpTransport::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            UdpTransportConfig::default(),
        )
        .unwrap();
        let srv_addr = server.local_addr();
        sock.send_to(&build_getstatus(Some("c1")), srv_addr)
            .unwrap();
        server.tick(50, now).unwrap();
        let mut buf = [0u8; 4096];
        let (len, _) = sock
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("statusResponse");
        assert!(len <= MAX_PACKETLEN);
        let status = parse_status_response(&buf[..len], srv_addr, 1).unwrap();
        assert_eq!(status.players.len(), 1);
        assert_eq!(status.players[0].name, "IndexedPlayer");

        // 3. `FS_APPEND_SYNC` offloads to background thread and flushes cleanly on close/shutdown.
        let fh = server
            .state
            .fs_open_write("server_events.log", true, true)
            .expect("open async append");
        assert_eq!(server.state.fs_write(fh, b"line1\n"), 6);
        assert_eq!(server.state.fs_write(fh, b"line2\n"), 6);
        server.state.fs_close(fh);
        if let Some(writer) = server.state.async_log_writer.as_ref() {
            writer.flush_all();
        }
        let log_path = root.join("etmain/server_events.log");
        assert_eq!(fs::read_to_string(&log_path).unwrap(), "line1\nline2\n");

        // Dropping client clears O(1) index and decrements active count.
        assert!(server.drop_client_slot(0, "bye", now));
        assert_eq!(server.state.lookup_client_slot(addr, 6400), None);
        assert_eq!(server.active_client_count(), 0);

        server.shutdown(now);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn suspicion_clips_rcon_report_scaled_votekick_and_disconnect_cleanup() {
        let mut obs_ps = PlayerState::default();
        obs_ps.persistant[PERS_TEAM] = 1;
        let host = MockNativeInterestHost {
            tracked: Vec::new(),
            sounds: Vec::new(),
            combat: vec![
                HostCombatEvent {
                    attacker: 0,
                    victim: 1,
                    hit: true,
                    headshot: true,
                    indirect: false,
                    damage: 50,
                    time_ms: 400,
                },
                HostCombatEvent {
                    attacker: 0,
                    victim: 1,
                    hit: true,
                    headshot: true,
                    indirect: false,
                    damage: 50,
                    time_ms: 410,
                },
                HostCombatEvent {
                    attacker: 0,
                    victim: 1,
                    hit: true,
                    headshot: true,
                    indirect: false,
                    damage: 50,
                    time_ms: 420,
                },
                HostCombatEvent {
                    attacker: 0,
                    victim: 1,
                    hit: true,
                    headshot: true,
                    indirect: false,
                    damage: 50,
                    time_ms: 430,
                },
            ],
            observer_ps: obs_ps,
        };
        let mut server = DedicatedServer::bind_with_hosts(
            test_server_config(),
            Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
            Box::new(host),
        )
        .expect("bind");
        let desc = MapDescriptor::native_world("review_arena");
        server
            .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
            .unwrap();

        let now = Instant::now();
        for (slot, name) in [(0, "Suspect"), (1, "Reporter"), (2, "Admin")] {
            let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 45000 + slot as u16);
            let mut uinfo = InfoString::new();
            uinfo.set("name", name).unwrap();
            uinfo
                .set(ETGOLD_USERINFO_KEY, &native_etgold_userinfo())
                .unwrap();
            let mut c =
                ServerClient::new_connected(slot, addr, 6500 + slot as u16, 910, uinfo, now);
            c.update_profile_for_mode(EtGoldServerMode::Native);
            c.state = ClientSlotState::Active;
            c.pure_verified = true;
            c.netchan.outgoing_sequence = 5; // simulate snapshots already sent
            server.state.set_client_slot(slot, c);
        }

        // Prime demo buffer and drain combat events (hidden-target hits trigger auto-flag + clip).
        server.tick(50, now).unwrap();
        assert!(server.suspicion().score(0) >= 45.0);
        let flagged = server.admin_review().flagged_players();
        assert_eq!(flagged.len(), 1);
        assert_eq!(flagged[0].client_num, 0);
        let clip_id = flagged[0].clip_ids[0];

        // RCON review commands (#81).
        let list_out = server.execute_console_command("review", now);
        assert!(list_out.contains("Suspect"));
        let clip_out = server.execute_console_command(&format!("review_clip {clip_id}"), now);
        assert!(clip_out.contains(&format!("Clip #{clip_id}")));
        let spec_out = server.execute_console_command("spectate_flag 2 next", now);
        assert!(spec_out.contains("spectating flagged client 0"));
        assert_eq!(server.admin_review().spectate_target(2), Some(0));

        // Client `/report` command files an additional clip and note.
        server.execute_client_command(1, "report 0 snapping through walls", false, now);
        assert!(server.admin_review().clip_count() >= 2);

        // Client `/callvote kick` starts a suspicion-scaled vote targeting slot 0.
        server.execute_client_command(1, "callvote kick 0", false, now);
        assert_eq!(server.callvote().active_kick_target(), Some(0));

        // Disconnecting slot 0 clears suspicion, review entry, spectate target, and kick vote.
        assert!(server.drop_client_slot(0, "left", now));
        assert_eq!(server.suspicion().score(0), 0.0);
        assert!(server.admin_review().flagged_players().is_empty());
        assert_eq!(server.admin_review().spectate_target(2), None);
        assert!(!server.callvote().is_active());
        // Clips remain retained for post-disconnect admin review.
        assert!(server.admin_review().clip(clip_id).is_some());
    }

    #[test]
    fn fingerprint_persistence_connect_matching_rcon_and_privacy_notice() {
        let root =
            std::env::temp_dir().join(format!("etgold-server-p82-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);

        let mut cfg = test_server_config();
        cfg.fs_homepath = root.clone();
        let mut server = DedicatedServer::bind(cfg.clone()).expect("bind");
        let desc = MapDescriptor::classic("oasis");
        server
            .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
            .unwrap();

        // Privacy disclosure notice is advertised in `sv_privacyNotice` serverinfo (#82).
        assert_eq!(server.privacy_notice(), Some(PRIVACY_DISCLOSURE_NOTICE));
        assert_eq!(
            server.state.build_serverinfo().get("sv_privacyNotice"),
            Some(PRIVACY_DISCLOSURE_NOTICE)
        );

        // Connect a player so a passive fingerprint record is created, then ban via `fp_ban`.
        let sock = UdpTransport::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            UdpTransportConfig::default(),
        )
        .unwrap();
        let srv_addr = server.local_addr();
        let now = Instant::now();
        let mut buf = [0u8; 4096];
        sock.send_to(&build_getchallenge(), srv_addr).unwrap();
        server.tick(50, now).unwrap();
        let (len, _) = sock
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("challenge");
        let ch = parse_challenge_response(&buf[..len]).unwrap().challenge;
        let mut uinfo = InfoString::new();
        uinfo.set("protocol", "84").unwrap();
        uinfo.set("qport", "7100").unwrap();
        uinfo.set("challenge", &ch.to_string()).unwrap();
        uinfo.set("name", "FpPlayerxxxxxxxxxxxx").unwrap();
        uinfo.set("cl_guid", "ABCDEF0123456789").unwrap();
        let pkt1 = build_connect_packet(&uinfo).unwrap();
        let pkt1_bucket = pkt1.len() / 16;
        sock.send_to(&pkt1, srv_addr).unwrap();
        server.tick(50, now).unwrap();
        let (len, _) = sock
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("connectResponse");
        assert_eq!(
            parse_oob_packet(&buf[..len], srv_addr, 0).unwrap(),
            OobPacket::ConnectResponse
        );

        let record_id = server.state.clients[0]
            .as_ref()
            .unwrap()
            .fingerprint_id
            .clone()
            .expect("fingerprint_id assigned");

        let ban_out = server.execute_console_command("fp_ban 0 7", now);
        assert!(ban_out.contains("Banned fingerprint"));
        let export_out = server
            .execute_console_command(&format!("fp_export {record_id} secret123 cheater"), now);
        assert!(export_out.contains("SharedBanEntry"));
        assert!(!export_out.contains("127.0.0.1"));

        let store_path = FingerprintStore::default_store_path(&root);
        server.flush_fingerprint_persistence();
        assert!(store_path.is_file(), "fp_ban must persist store to disk");
        server.shutdown(now);
        // Drain any Netchan disconnect datagram sent by `server.shutdown` before reusing `sock`.
        while sock.try_recv_from(&mut buf).unwrap().is_some() {}

        // Restarting a fresh server reloads the persisted ban and flags a matching reconnect (#82).
        let mut server2 = DedicatedServer::bind(cfg).expect("bind 2");
        server2
            .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
            .unwrap();
        assert_eq!(
            server2
                .fingerprints()
                .active_bans(current_unix_epoch_secs())
                .len(),
            1
        );

        let t2 = now + Duration::from_secs(5);
        sock.send_to(&build_getchallenge(), server2.local_addr())
            .unwrap();
        server2.tick(50, t2).unwrap();
        let (len, _) = loop {
            let (len, from) = sock
                .recv_with_timeout(&mut buf, Duration::from_secs(1))
                .unwrap()
                .expect("challenge 2");
            if from == server2.local_addr() {
                break (len, from);
            }
        };
        let ch2 = parse_challenge_response(&buf[..len]).unwrap().challenge;
        uinfo.set("challenge", &ch2.to_string()).unwrap();
        // Keep the connect packet in the same 16-byte length bucket regardless of random challenge
        // decimal width so the JA3 handshake bucket is deterministic across test runs.
        let mut pkt2 = build_connect_packet(&uinfo).unwrap();
        if pkt2.len() / 16 != pkt1_bucket {
            for pad_len in 0..32 {
                let name = format!("FpPlayer{}", "x".repeat(pad_len));
                uinfo.set("name", &name).unwrap();
                let candidate = build_connect_packet(&uinfo).unwrap();
                if candidate.len() / 16 == pkt1_bucket {
                    pkt2 = candidate;
                    break;
                }
            }
        }
        assert_eq!(pkt2.len() / 16, pkt1_bucket);
        sock.send_to(&pkt2, server2.local_addr()).unwrap();
        server2.tick(50, t2).unwrap();
        // Default policy is flag-only (`sv_fingerprintAutoKick 0`): client connects AND is flagged.
        assert_eq!(server2.active_client_count(), 1);
        assert!(
            server2
                .admin_review()
                .flagged_players()
                .iter()
                .any(|e| e.client_num == 0),
            "reconnecting banned fingerprint must be flagged for admin review"
        );

        let unban_out = server2.execute_console_command(&format!("fp_unban {record_id}"), t2);
        assert!(unban_out.contains("Cleared ban"));
        let purge_out = server2.execute_console_command("fp_purge", t2);
        assert!(purge_out.contains("Purged"));

        server2.shutdown(t2);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn egw_territory_map_initializes_engine_publishes_configstrings_and_ticks_capture() {
        use etgold_bsp::{EGW_FORMAT_VERSION, EgwTerritoryRegion};

        use crate::territory::{
            CS_TERRITORY_CAPPOINTS_BASE, CS_TERRITORY_LINKS_BASE, CS_TERRITORY_META,
            CS_TERRITORY_REGIONS_BASE, TERRITORY_WIRE_VERSION, parse_territory_meta_wire,
        };

        let root = std::env::temp_dir().join(format!(
            "etgold-server-territory-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let maps_dir = root.join("etmain/maps");
        fs::create_dir_all(&maps_dir).unwrap();

        let manifest = EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "valley_front".to_owned(),
            world_mins: [-4096.0, -4096.0, -256.0],
            world_maxs: [4096.0, 4096.0, 1024.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: concat!(
                "{\n\"classname\" \"worldspawn\"\n}\n",
                "{\n\"classname\" \"territory_capture_point\"\n\"region_id\" \"mid\"\n",
                "\"point_name\" \"A\"\n\"origin\" \"0 0 64\"\n\"radius\" \"256\"\n}\n",
            )
            .to_owned(),
            territory_links: vec![
                ("axis_hq".to_owned(), "mid".to_owned()),
                ("mid".to_owned(), "allies_hq".to_owned()),
            ],
            interior_lightmaps: Vec::new(),
            sun: Default::default(),
            probe_volume: None,
            command_map: None,
            tiles: Vec::new(),
            instances: Vec::new(),
            collision_brushes: Vec::new(),
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: vec![
                EgwTerritoryRegion {
                    id: "axis_hq".to_owned(),
                    name: "Axis Base".to_owned(),
                    mins: [-3000.0, -512.0, -64.0],
                    maxs: [-1500.0, 512.0, 512.0],
                    is_hq_team: Some("axis".to_owned()),
                },
                EgwTerritoryRegion {
                    id: "mid".to_owned(),
                    name: "Central Bridge".to_owned(),
                    mins: [-512.0, -512.0, -64.0],
                    maxs: [512.0, 512.0, 512.0],
                    is_hq_team: None,
                },
                EgwTerritoryRegion {
                    id: "allies_hq".to_owned(),
                    name: "Allies Base".to_owned(),
                    mins: [1500.0, -512.0, -64.0],
                    maxs: [3000.0, 512.0, 512.0],
                    is_hq_team: Some("allies".to_owned()),
                },
            ],
            materials: Vec::new(),
            grass_layers: Vec::new(),
        };
        let manifest_text = manifest.to_manifest_string().expect("serialize egw");
        fs::write(maps_dir.join("valley_front.egw"), manifest_text).unwrap();

        let mut obs_ps = PlayerState {
            origin: Vec3::new(0.0, 0.0, 64.0),
            pm_type: PmType::Normal as i32,
            ..Default::default()
        };
        obs_ps.stats[STAT_HEALTH] = 100;
        obs_ps.persistant[PERS_TEAM] = 1;

        let host = MockNativeInterestHost {
            tracked: Vec::new(),
            sounds: Vec::new(),
            combat: Vec::new(),
            observer_ps: obs_ps,
        };
        let mut cfg = test_server_config();
        cfg.fs_basepath = root.clone();
        cfg.fs_homepath = root.clone();
        cfg.gametype = GT_WOLF_TERRITORY;
        cfg.max_clients = 128;

        let mut server = DedicatedServer::bind_with_hosts(
            cfg,
            Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
            Box::new(host),
        )
        .expect("bind");
        assert!(server.territory_engine().is_none());

        let desc = server.map_descriptor("valley_front");
        assert!(desc.is_egw_world);
        assert_eq!(desc.gametype, GT_WOLF_TERRITORY);
        assert_eq!(desc.required_mode(), EtGoldServerMode::Native);

        server
            .load_map_from_vfs(&desc)
            .expect("load egw territory map");
        let engine = server
            .territory_engine()
            .expect("territory engine initialized");
        assert_eq!(engine.mode(), TerritoryMode::Territory);
        assert_eq!(engine.regions().len(), 3);
        assert_eq!(engine.links().len(), 2);

        let meta_raw = server.state.get_configstring(CS_TERRITORY_META);
        let meta = parse_territory_meta_wire(&meta_raw).expect("valid CS_TERRITORY_META");
        assert_eq!(meta.version, TERRITORY_WIRE_VERSION);
        assert_eq!(meta.mode, TerritoryMode::Territory);
        assert_eq!(meta.region_count, 3);
        assert_eq!(meta.link_count, 2);
        assert!(
            server
                .state
                .get_configstring(CS_TERRITORY_REGIONS_BASE)
                .contains("Central Bridge")
        );
        assert_eq!(
            server.state.get_configstring(CS_TERRITORY_LINKS_BASE),
            "0-1,1-2"
        );
        assert!(
            !server
                .state
                .get_configstring(CS_TERRITORY_CAPPOINTS_BASE)
                .is_empty()
        );

        // Place an active living Axis player inside the Mid capture point and tick to capture.
        let now = Instant::now();
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 46100);
        let mut uinfo = InfoString::new();
        uinfo.set("name", "AxisCapper").unwrap();
        uinfo
            .set(ETGOLD_USERINFO_KEY, &native_etgold_userinfo())
            .unwrap();
        let mut client = ServerClient::new_connected(0, addr, 6600, 999, uinfo, now);
        client.update_profile_for_mode(EtGoldServerMode::Native);
        client.state = ClientSlotState::Active;
        client.pure_verified = true;
        server.state.set_client_slot(0, client);

        for step in 0u64..12 {
            server
                .tick(1000, now + Duration::from_millis(step * 50))
                .expect("tick territory");
        }
        assert_eq!(
            server.territory_engine().unwrap().regions()[1].owner,
            EntityTeam::Axis
        );
        assert!(
            server
                .state
                .get_configstring(CS_TERRITORY_REGIONS_BASE)
                .contains("mid,Central Bridge,1,1,100,"),
            "updated region ownership must be published via configstring"
        );

        // Switching to a classic map clears the territory engine.
        let classic = MapDescriptor::classic("oasis");
        server
            .load_map_with_world(&classic, Box::new(IbspCollisionWorld::empty()))
            .expect("load classic");
        assert!(server.territory_engine().is_none());

        server.shutdown(now);
        let _ = fs::remove_dir_all(&root);
    }

    fn client_queued_commands(client: &ServerClient) -> Vec<String> {
        (1..=client.reliable_sequence)
            .filter_map(|seq| {
                std::str::from_utf8(client.server_command_bytes(seq))
                    .ok()
                    .map(str::to_owned)
            })
            .collect()
    }

    fn make_active_native_client(slot: usize, name: &str, port: u16, now: Instant) -> ServerClient {
        let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        let mut uinfo = InfoString::new();
        uinfo.set("name", name).unwrap();
        uinfo
            .set(ETGOLD_USERINFO_KEY, &native_etgold_userinfo())
            .unwrap();
        let mut client =
            ServerClient::new_connected(slot, addr, port, 1000 + slot as i32, uinfo, now);
        client.update_profile_for_mode(EtGoldServerMode::Native);
        client.state = ClientSlotState::Active;
        client.pure_verified = true;
        client
    }

    #[test]
    fn sv_min_view_and_fog_dist_sync_to_systeminfo_and_observer_view() {
        use etgold_net::{
            MIN_SERVER_VIEW_DIST, SV_FOG_DIST_KEY, SV_MIN_VIEW_DIST_KEY,
            parse_systeminfo_view_limits,
        };

        let mut cfg = test_server_config();
        cfg.sv_min_view_dist = 100.0; // clamps to MIN_SERVER_VIEW_DIST (256)
        cfg.sv_fog_dist = 0.0; // unset -> omitted from CS_SYSTEMINFO

        let mut far_enemy = EntityState {
            number: 1,
            ..EntityState::default()
        };
        far_enemy.pos.tr_base = Vec3::new(1500.0, 0.0, 24.0);
        let mut obs_ps = PlayerState {
            client_num: 0,
            origin: Vec3::new(0.0, 0.0, 24.0),
            viewheight: 48,
            ..PlayerState::default()
        };
        obs_ps.persistant[PERS_TEAM] = 1;

        let host = MockNativeInterestHost {
            tracked: vec![TrackedEntity::new(
                far_enemy,
                EntityTeam::Allies,
                true,
                Vec3::new(-18.0, -18.0, -24.0),
                Vec3::new(18.0, 18.0, 48.0),
            )],
            sounds: Vec::new(),
            combat: Vec::new(),
            observer_ps: obs_ps,
        };
        let mut server = DedicatedServer::bind_with_hosts(
            cfg,
            Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
            Box::new(host),
        )
        .expect("bind");
        let desc = MapDescriptor::native_world("fog_view_test");
        server
            .load_map_with_world(&desc, Box::new(EgwCollisionWorld::empty()))
            .expect("load native map");

        // Cvars are registered SYSTEMINFO; unset sv_fogDist is omitted from CS_SYSTEMINFO.
        let min_cvar = server.state.cvars.get(SV_MIN_VIEW_DIST_KEY).unwrap();
        assert!(min_cvar.flags().contains(CvarFlags::SYSTEMINFO));
        let fog_cvar = server.state.cvars.get(SV_FOG_DIST_KEY).unwrap();
        assert!(fog_cvar.flags().contains(CvarFlags::SYSTEMINFO));

        let sys_initial = server.state.build_systeminfo();
        assert_eq!(
            sys_initial.get(SV_MIN_VIEW_DIST_KEY),
            Some(MIN_SERVER_VIEW_DIST.to_string().as_str())
        );
        assert!(sys_initial.get(SV_FOG_DIST_KEY).is_none());

        // Live cvar change updates config, CS_SYSTEMINFO, and ObserverView::view_distance.
        let now = Instant::now();
        let client = make_active_native_client(0, "Observer", 46200, now);
        server.state.set_client_slot(0, client);

        // At 1500u (> NEAR_ENTITY_DISTANCE = 1024u), priority accumulates ~0.94/tick so 2 ticks
        // cross the 1.0 emission threshold.
        server.send_client_messages(now);
        server.send_client_messages(now + Duration::from_millis(25));
        assert!(
            server.state.clients[0]
                .as_ref()
                .unwrap()
                .interest_state
                .is_enemy_emitted(1),
            "enemy at 1500u is visible when fog is unset"
        );

        let _ = server.execute_console_command("set sv_fogDist 512", now);
        let _ = server.execute_console_command("set sv_minViewDist 300", now);
        let raw_sys = server.state.get_configstring(CS_SYSTEMINFO);
        let parsed = parse_systeminfo_view_limits(&InfoString::parse(&raw_sys));
        assert_eq!(parsed.min_view_dist, Some(300.0));
        assert_eq!(parsed.fog_dist, Some(512.0));

        // Reset interest state and verify ObserverView::view_distance (512) culls enemy at 1500u.
        server.state.clients[0]
            .as_mut()
            .unwrap()
            .interest_state
            .clear();
        server.send_client_messages(now + Duration::from_millis(50));
        server.send_client_messages(now + Duration::from_millis(75));
        assert!(
            !server.state.clients[0]
                .as_ref()
                .unwrap()
                .interest_state
                .is_enemy_emitted(1),
            "sv_fogDist 512 must cap ObserverView::view_distance and cull 1500u enemy"
        );

        // Clearing sv_fogDist back to 0 removes it from CS_SYSTEMINFO and restores visibility.
        let _ = server.execute_console_command("set sv_fogDist 0", now);
        assert!(
            server
                .state
                .build_systeminfo()
                .get(SV_FOG_DIST_KEY)
                .is_none()
        );
        server.send_client_messages(now + Duration::from_millis(100));
        server.send_client_messages(now + Duration::from_millis(125));
        assert!(
            server.state.clients[0]
                .as_ref()
                .unwrap()
                .interest_state
                .is_enemy_emitted(1)
        );
        server.shutdown(now);
    }

    #[test]
    fn territory_events_match_won_commands_fireteams_and_native_vehicle_spawn_supply() {
        use etgold_bsp::{EGW_FORMAT_VERSION, EgwTerritoryRegion};

        let root = std::env::temp_dir().join(format!(
            "etgold-server-territory-full-{}",
            std::process::id()
        ));
        let maps_dir = root.join("etmain").join("maps");
        fs::create_dir_all(&maps_dir).unwrap();

        let entity_lump = concat!(
            "{\n\"classname\" \"team_CTF_redspawn\"\n",
            "\"origin\" \"-2200 0 48\"\n\"angle\" \"0\"\n}\n",
            "{\n\"classname\" \"team_CTF_redspawn\"\n",
            "\"origin\" \"0 120 48\"\n\"angle\" \"90\"\n}\n",
            "{\n\"classname\" \"team_CTF_redspawn\"\n",
            "\"origin\" \"900 0 48\"\n\"angle\" \"0\"\n}\n",
            "{\n\"classname\" \"team_CTF_bluespawn\"\n",
            "\"origin\" \"2200 0 48\"\n\"angle\" \"180\"\n}\n",
            "{\n\"classname\" \"territory_capture_point\"\n\"region_id\" \"mid\"\n",
            "\"point_name\" \"Bridge\"\n\"origin\" \"0 0 48\"\n\"radius\" \"256\"\n}\n",
            "{\n\"classname\" \"territory_capture_point\"\n\"region_id\" \"allies_hq\"\n",
            "\"point_name\" \"AlliesHQ\"\n\"origin\" \"2200 0 48\"\n\"radius\" \"256\"\n}\n",
        );
        let manifest = EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "frontline_bridge".to_owned(),
            world_mins: [-4096.0, -4096.0, -512.0],
            world_maxs: [4096.0, 4096.0, 2048.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: entity_lump.to_owned(),
            territory_links: vec![
                ("axis_hq".to_owned(), "mid".to_owned()),
                ("mid".to_owned(), "east".to_owned()),
                ("east".to_owned(), "allies_hq".to_owned()),
            ],
            interior_lightmaps: Vec::new(),
            sun: Default::default(),
            probe_volume: None,
            command_map: None,
            tiles: Vec::new(),
            instances: Vec::new(),
            collision_brushes: Vec::new(),
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: vec![
                EgwTerritoryRegion {
                    id: "axis_hq".to_owned(),
                    name: "Axis Base".to_owned(),
                    mins: [-2600.0, -512.0, -64.0],
                    maxs: [-1800.0, 512.0, 512.0],
                    is_hq_team: Some("axis".to_owned()),
                },
                EgwTerritoryRegion {
                    id: "mid".to_owned(),
                    name: "Central Bridge".to_owned(),
                    mins: [-512.0, -512.0, -64.0],
                    maxs: [512.0, 512.0, 512.0],
                    is_hq_team: None,
                },
                EgwTerritoryRegion {
                    id: "east".to_owned(),
                    name: "East Ridge".to_owned(),
                    mins: [700.0, -512.0, -64.0],
                    maxs: [1400.0, 512.0, 512.0],
                    is_hq_team: None,
                },
                EgwTerritoryRegion {
                    id: "allies_hq".to_owned(),
                    name: "Allies Base".to_owned(),
                    mins: [1800.0, -512.0, -64.0],
                    maxs: [2600.0, 512.0, 512.0],
                    is_hq_team: Some("allies".to_owned()),
                },
            ],
            materials: Vec::new(),
            grass_layers: Vec::new(),
        };
        fs::write(
            maps_dir.join("frontline_bridge.egw"),
            manifest.to_manifest_string().unwrap(),
        )
        .unwrap();

        let mut cfg = test_server_config();
        cfg.fs_basepath = root.clone();
        cfg.fs_homepath = root.clone();
        cfg.gametype = GT_WOLF_TERRITORY;
        cfg.max_clients = 128;

        let mut server = DedicatedServer::bind_with_hosts(
            cfg,
            Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
            Box::new(NativeVehicleGameHost::new()),
        )
        .expect("bind");
        let desc = server.map_descriptor("frontline_bridge");
        server
            .load_map_from_vfs(&desc)
            .expect("load egw territory map");

        let now = Instant::now();
        // Connect Axis slots 0, 2, and Native extended slot 70 (even -> Axis).
        for (slot, name, port) in [
            (0usize, "AxisLead", 46300u16),
            (2usize, "AxisEngi", 46302u16),
            (70usize, "AxisNative70", 46370u16),
        ] {
            let client = make_active_native_client(slot, name, port, now);
            server.state.set_client_slot(slot, client);
            server.seed_initial_territory_sync_for_client(slot);
            server
                .hosts
                .active_mut()
                .client_begin(slot as i32, &mut server.state)
                .expect("client_begin");
        }
        // Connect Allies slot 1 (odd -> Allies).
        let allies_c = make_active_native_client(1, "AlliesSaboteur", 46301, now);
        server.state.set_client_slot(1, allies_c);
        server.seed_initial_territory_sync_for_client(1);
        server
            .hosts
            .active_mut()
            .client_begin(1, &mut server.state)
            .expect("allies begin");

        // 1. Expanded Native Fireteam commands: create, invite, apply, kick, promote, leave,
        // disband.
        server.execute_client_command(0, "fireteam create", false, now);
        server.execute_client_command(0, "fireteam invite 2", false, now);
        server.execute_client_command(70, "fireteam apply Anton", false, now);
        {
            let ft = server
                .territory_engine()
                .unwrap()
                .fireteams
                .fireteam_of(0)
                .expect("axis fireteam");
            assert_eq!(ft.name, NATIVE_FIRETEAM_NAMES_AXIS[0]);
            assert_eq!(ft.leader_client_num, 0);
            assert_eq!(ft.members, vec![0, 2, 70]);
        }
        let ft_cs = server.state.get_configstring(CS_FIRETEAMS);
        assert!(ft_cs.contains(r"\n\Anton\"));
        // 32-hex-digit 128-bit mask with bits 0, 2, and 70 set:
        // bit 70 = 1 << 6 in word 2 (`00000040`), bits 0|2 = `00000005` in word 0.
        assert!(
            ft_cs.contains(r"\c\00000000000000400000000000000005"),
            "unexpected 128-bit fireteam mask in {ft_cs}"
        );

        server.execute_client_command(0, "fireteam promote 2", false, now);
        assert_eq!(
            server
                .territory_engine()
                .unwrap()
                .fireteams
                .fireteam_of(0)
                .unwrap()
                .leader_client_num,
            2
        );
        server.execute_client_command(2, "fireteam kick 70", false, now);
        assert!(
            server
                .territory_engine()
                .unwrap()
                .fireteams
                .fireteam_of(70)
                .is_none()
        );
        server.execute_client_command(0, "fireteam leave", false, now);
        assert!(
            server
                .territory_engine()
                .unwrap()
                .fireteams
                .fireteam_of(0)
                .is_none()
        );
        server.execute_client_command(2, "fireteam disband", false, now);
        assert!(server.territory_engine().unwrap().fireteams.is_empty());

        // Recreate fireteam with slot 0 as leader and slot 2 as Engineer.
        server.execute_client_command(0, "fireteam create", false, now);
        server.execute_client_command(0, "fireteam invite 2", false, now);
        server.execute_client_command(2, "class engineer", false, now);

        // 2. Capture Central Bridge (region 1) by Axis -> check RegionOwnerChanged broadcast.
        server
            .territory_engine_mut()
            .unwrap()
            .set_region_owner(2, EntityTeam::Allies)
            .unwrap();
        // Move slot 0 inside Mid capture point and tick to capture.
        server.execute_client_command(0, "setspawnpt axis_hq", false, now);
        // Directly position Axis Lead at Mid via territory_engine test setup + tick:
        server
            .territory_engine_mut()
            .unwrap()
            .set_region_owner(1, EntityTeam::Axis)
            .unwrap();
        // Force an event via capture tick by resetting mid to Neutral and ticking with a player,
        // or test cut-off + reconnect events via set_region_owner transitions.
        // Set `mid` to Neutral, then set `east` to Axis (cut off because `mid` is Neutral!)
        server
            .territory_engine_mut()
            .unwrap()
            .set_region_owner(1, EntityTeam::Neutral)
            .unwrap();
        server
            .territory_engine_mut()
            .unwrap()
            .set_region_owner(2, EntityTeam::Axis)
            .unwrap();
        server.flush_territory_events_and_configstrings();
        assert!(!server.territory_engine().unwrap().regions()[2].supplied);

        // Selecting a cut-off region spawn via `setspawnpt east` is rejected with a `cpm` notice.
        server.execute_client_command(0, "setspawnpt east", false, now);
        let c0_cmds = client_queued_commands(server.state.clients[0].as_ref().unwrap());
        assert!(
            c0_cmds.iter().any(|c| c.contains("cut off from HQ")),
            "cut-off spawnpt must send cpm rejection, got {c0_cmds:?}"
        );

        // Reconnect `east` by giving Axis ownership of `mid`: emits RegionReconnected broadcast!
        server
            .territory_engine_mut()
            .unwrap()
            .set_region_owner(1, EntityTeam::Axis)
            .unwrap();
        server
            .tick(50, now + Duration::from_millis(50))
            .expect("tick");
        let c0_cmds = client_queued_commands(server.state.clients[0].as_ref().unwrap());
        assert!(
            c0_cmds.iter().any(|c| c.contains("reconnected to HQ")),
            "expected RegionReconnected broadcast, got {c0_cmds:?}"
        );

        // 3. `rally` in cut-off vs supplied region + `setspawnpt rally`.
        // Disconnect `mid` -> `east` becomes cut off again; check RegionCutOff broadcast.
        server
            .territory_engine_mut()
            .unwrap()
            .set_region_owner(1, EntityTeam::Neutral)
            .unwrap();
        server
            .tick(50, now + Duration::from_millis(100))
            .expect("tick");
        assert!(
            client_queued_commands(server.state.clients[0].as_ref().unwrap())
                .iter()
                .any(|c| c.contains("is cut off from HQ"))
        );

        // Reconnect `mid` to Axis so Axis HQ (`axis_hq`) and `mid` are supplied.
        server
            .territory_engine_mut()
            .unwrap()
            .set_region_owner(1, EntityTeam::Axis)
            .unwrap();
        server.flush_territory_events_and_configstrings();

        // Slot 0 is currently at Axis HQ (`(-2200, 0, 48)`), which is friendly & supplied!
        // Ensure enemy slot 1 is far away (`(2200, 0, 48)`).
        server.execute_client_command(0, "rally", false, now);
        assert_eq!(server.territory_engine().unwrap().rally_points().len(), 1);
        assert!(
            client_queued_commands(server.state.clients[0].as_ref().unwrap())
                .iter()
                .any(|c| c.contains("deployed a rally point"))
        );

        // Select rally spawn for slot 0 and verify `territory_client_sync` carries `is_rally = 1`.
        server.execute_client_command(0, "setspawnpt rally", false, now);
        let sync_val = server
            .state
            .vm_ext_get_value("etgold_territory_client:0")
            .expect("territory client sync");
        assert!(sync_val.starts_with("1|1|1|"), "got {sync_val}");

        // Verify rally consumption before step 4's explosion at Axis HQ destroys colocated spawns.
        let initial_rally_spawns =
            server.territory_engine().unwrap().rally_points()[&0].remaining_spawns;
        server
            .state
            .cvar_set_description(TERRITORY_HOST_EVENT_KEY, "rally_consumed:0");
        server
            .tick(50, now + Duration::from_millis(125))
            .expect("tick rally consume");
        assert_eq!(
            server.territory_engine().unwrap().rally_points()[&0].remaining_spawns,
            initial_rally_spawns - 1
        );

        // 4. `construct_spawn` + `WP_PLIERS` proximity build + enemy sabotage destruction.
        // Start forward spawn in supplied region (slot 2 is Engineer at Axis HQ).
        server.execute_client_command(2, "construct_spawn", false, now);
        assert_eq!(server.territory_engine().unwrap().forward_spawns().len(), 1);
        let fs_id = *server
            .territory_engine()
            .unwrap()
            .forward_spawns()
            .keys()
            .next()
            .unwrap();
        assert!(!server.territory_engine().unwrap().forward_spawns()[&fs_id].constructed);
        // Simulate engineer `WP_PLIERS` proximity progress via host event channel
        // (3.0s * 25%/sec = 75%).
        server
            .state
            .cvar_set_description(TERRITORY_HOST_EVENT_KEY, "pliers:2:3.0");
        server
            .tick(50, now + Duration::from_millis(150))
            .expect("tick pliers");
        assert!(
            server.territory_engine().unwrap().forward_spawns()[&fs_id].constructed,
            "WP_PLIERS proximity progress must finish forward spawn"
        );
        assert!(
            client_queued_commands(server.state.clients[0].as_ref().unwrap())
                .iter()
                .any(|c| c.contains("constructed a forward spawn"))
        );

        // Enemy explosion at forward spawn origin destroys it and broadcasts ForwardSpawnDestroyed.
        let fs_origin = server.territory_engine().unwrap().forward_spawns()[&fs_id].origin;
        server.state.cvar_set_description(
            TERRITORY_HOST_EVENT_KEY,
            &format!(
                "explosion:1:{:.1}:{:.1}:{:.1}:256.0:300",
                fs_origin.x, fs_origin.y, fs_origin.z
            ),
        );
        server
            .tick(50, now + Duration::from_millis(200))
            .expect("tick explosion");
        assert!(
            server
                .territory_engine()
                .unwrap()
                .forward_spawns()
                .is_empty()
        );
        assert!(
            client_queued_commands(server.state.clients[0].as_ref().unwrap())
                .iter()
                .any(|c| c.contains("forward spawn in Axis Base was destroyed"))
        );

        // 5. `setspawnpt east` spawn + cut-off resupply blocking & restore.

        // Select supplied `east` spawn (`900 0 48`), reconnect slot 0 via `client_begin` at `east`,
        // then cut off `east` by neutralizing `mid` and verify `resupply` is blocked!
        server.execute_client_command(0, "setspawnpt east", false, now);
        server
            .hosts
            .active_mut()
            .client_begin(0, &mut server.state)
            .expect("respawn slot 0 at east");
        assert_eq!(
            server.hosts.active().client_player_state(0).origin,
            Vec3::new(900.0, 0.0, 48.0)
        );
        server
            .territory_engine_mut()
            .unwrap()
            .set_region_owner(1, EntityTeam::Neutral)
            .unwrap();
        server.flush_territory_events_and_configstrings();
        server.execute_client_command(0, "resupply", false, now);
        assert!(
            client_queued_commands(server.state.clients[0].as_ref().unwrap())
                .iter()
                .any(|c| c.contains("Resupply disabled: region is cut off from HQ!")),
            "cut-off player in east must have resupply rejected"
        );
        // Reconnect `mid` to Axis -> `east` regains supply and `resupply` succeeds.
        server
            .territory_engine_mut()
            .unwrap()
            .set_region_owner(1, EntityTeam::Axis)
            .unwrap();
        server.flush_territory_events_and_configstrings();
        server.execute_client_command(0, "resupply", false, now);
        assert!(
            client_queued_commands(server.state.clients[0].as_ref().unwrap())
                .iter()
                .any(|c| c.contains("Resupplied health and ammo.")),
            "reconnected player in east must be able to resupply"
        );

        // 6. MatchEnded sets CS_MULTI_MAPWINNER, CS_INTERMISSION, CS_INTERMISSION_START_TIME.
        server.apply_territory_match_ended(MatchOutcome {
            winner: Some(EntityTeam::Axis),
            reason: WinReason::EnemyHqCaptured,
        });
        assert_eq!(server.state.get_configstring(CS_MULTI_MAPWINNER), r"\w\0");
        assert_eq!(server.state.get_configstring(CS_INTERMISSION), "1");
        assert_ne!(
            server.state.get_configstring(CS_INTERMISSION_START_TIME),
            "0"
        );
        assert!(
            client_queued_commands(server.state.clients[0].as_ref().unwrap())
                .iter()
                .any(|c| c.contains("Axis win!"))
        );

        server.shutdown(now);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn server_state_cvar_modification_count_tracks_mutations_for_fast_path() {
        let mut server = DedicatedServer::bind(test_server_config()).expect("bind");
        let (handle, mod0, _, _, _) =
            server
                .state
                .cvar_register("g_fastpath_test", "10", CvarFlags::ARCHIVE.bits());
        assert_eq!(server.state.cvar_modification_count(handle), Some(mod0));
        assert_eq!(server.state.cvar_modification_count(0), None);
        assert_eq!(server.state.cvar_modification_count(-1), None);
        assert_eq!(server.state.cvar_modification_count(handle + 99), None);

        // Setting the same value does not bump modification_count.
        server.state.cvar_set("g_fastpath_test", "10");
        assert_eq!(server.state.cvar_modification_count(handle), Some(mod0));

        // Mutating the value bumps modification_count in lockstep with cvar_update.
        server.state.cvar_set("g_fastpath_test", "42");
        let mod1 = server.state.cvar_modification_count(handle).unwrap();
        assert_eq!(mod1, mod0 + 1);
        let (updated_mod, _, ival, sval) = server.state.cvar_update(handle).unwrap();
        assert_eq!(updated_mod, mod1);
        assert_eq!(ival, 42);
        assert_eq!(sval, "42");
    }

    #[test]
    fn build_systeminfo_caches_discoverable_maps_and_coalesces_info_broadcasts() {
        let root = std::env::temp_dir().join(format!(
            "etgold-server-map-cache-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let maps_dir = root.join("etmain/maps");
        fs::create_dir_all(&maps_dir).unwrap();
        fs::write(maps_dir.join("oasis.bsp"), b"IBSP").unwrap();

        let mut cfg = test_server_config();
        cfg.fs_basepath = root.clone();
        cfg.fs_homepath = root.clone();
        cfg.advertise_etgold_info = true;
        let mut server = DedicatedServer::bind(cfg).expect("bind");

        let initial_recomps = server.state.discoverable_maps_cache.recomputations();
        let sys1 = server.state.build_systeminfo();
        let sys2 = server.state.build_systeminfo();
        assert_eq!(sys1.get(SV_ETGOLD_MAPS_KEY), sys2.get(SV_ETGOLD_MAPS_KEY));
        assert_eq!(
            server.state.discoverable_maps_cache.recomputations(),
            initial_recomps
        );

        // Coalescing defers repeated SERVERINFO/SYSTEMINFO broadcasts during GAME_INIT.
        server.state.info_broadcast_coalescer.begin_batch();
        let _ = server.state.cvar_register(
            "g_batch_info_a",
            "1",
            (CvarFlags::SERVERINFO | CvarFlags::SYSTEMINFO).bits(),
        );
        let _ = server
            .state
            .cvar_register("g_batch_info_b", "2", CvarFlags::SERVERINFO.bits());
        assert!(!server.state.get_configstring(0).contains("g_batch_info_a"));
        let pending = server.state.info_broadcast_coalescer.end_batch();
        assert_eq!(pending, CvarFlags::SERVERINFO | CvarFlags::SYSTEMINFO);
        server.state.flush_info_configstrings(pending);
        assert!(server.state.get_configstring(0).contains("g_batch_info_a"));
        assert!(server.state.get_configstring(0).contains("g_batch_info_b"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn load_map_by_name_loads_bsp_with_vehicles_in_single_pass() {
        let root = std::env::temp_dir().join(format!(
            "etgold-server-single-pass-map-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let maps_dir = root.join("etmain/maps");
        fs::create_dir_all(&maps_dir).unwrap();

        let entity_text = concat!(
            "{\n\"classname\" \"worldspawn\"\n}\n",
            "{\n\"classname\" \"vehicle_spawn\"\n\"vehicle_type\" \"panzer\"\n",
            "\"origin\" \"0 0 64\"\n}\n\0",
        )
        .as_bytes();
        let mut bsp = vec![0u8; 144];
        bsp[0..4].copy_from_slice(b"IBSP");
        bsp[4..8].copy_from_slice(&47i32.to_le_bytes());
        bsp[8..12].copy_from_slice(&(144i32).to_le_bytes());
        bsp[12..16].copy_from_slice(&(entity_text.len() as i32).to_le_bytes());
        bsp.extend_from_slice(entity_text);
        fs::write(maps_dir.join("motor_pool.bsp"), &bsp).unwrap();

        let mut cfg = test_server_config();
        cfg.fs_basepath = root.clone();
        cfg.fs_homepath = root.clone();
        let mut server = DedicatedServer::bind(cfg).expect("bind");

        server
            .load_map_by_name("motor_pool")
            .expect("load_map_by_name");
        assert_eq!(server.state.mode, EtGoldServerMode::Native);
        assert_eq!(server.state.world.map_name, "motor_pool");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fingerprint_maintenance_staggers_connects_and_caps_per_tick_with_cursor() {
        let mut cfg = test_server_config();
        cfg.max_clients = 8;
        let mut server = DedicatedServer::bind(cfg).expect("bind");
        let now = Instant::now();

        for slot in 0..5usize {
            let client =
                make_active_native_client(slot, &format!("P{slot}"), 47000 + slot as u16, now);
            let expected_eval = now + crate::client::FINGERPRINT_EVAL_STAGGER_STEP * (slot as u32);
            assert_eq!(client.last_fingerprint_eval_at, expected_eval);
            server.state.set_client_slot(slot, client);
        }

        // Advance well past 30s so all 5 slots are due simultaneously.
        let due_now = now + FINGERPRINT_EVAL_INTERVAL + Duration::from_secs(5);
        server.periodic_fingerprint_maintenance(due_now);
        let updated_t1 = (0..5usize)
            .filter(|&s| {
                server.state.clients[s]
                    .as_ref()
                    .is_some_and(|c| c.last_fingerprint_eval_at == due_now)
            })
            .count();
        assert_eq!(updated_t1, MAX_FINGERPRINT_EVALS_PER_TICK);

        // Next two ticks rotate the cursor across the remaining due clients.
        server.periodic_fingerprint_maintenance(due_now);
        let updated_t2 = (0..5usize)
            .filter(|&s| {
                server.state.clients[s]
                    .as_ref()
                    .is_some_and(|c| c.last_fingerprint_eval_at == due_now)
            })
            .count();
        assert_eq!(updated_t2, MAX_FINGERPRINT_EVALS_PER_TICK * 2);

        server.periodic_fingerprint_maintenance(due_now);
        let updated_t3 = (0..5usize)
            .filter(|&s| {
                server.state.clients[s]
                    .as_ref()
                    .is_some_and(|c| c.last_fingerprint_eval_at == due_now)
            })
            .count();
        assert_eq!(updated_t3, 5);
    }

    #[test]
    fn territory_typed_bridge_sync_drains_dirty_only_and_gates_idle_configstrings() {
        use etgold_bsp::{EGW_FORMAT_VERSION, EgwTerritoryRegion};

        let root = std::env::temp_dir().join(format!(
            "etgold-server-territory-perf-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let maps_dir = root.join("etmain/maps");
        fs::create_dir_all(&maps_dir).unwrap();

        let entity_lump = concat!(
            "{\n\"classname\" \"worldspawn\"\n}\n",
            "{\n\"classname\" \"team_CTF_redspawn\"\n\"origin\" \"-1000 0 48\"\n}\n",
            "{\n\"classname\" \"team_CTF_bluespawn\"\n\"origin\" \"1000 0 48\"\n}\n",
        );
        let manifest = EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "rev_gate_valley".to_owned(),
            world_mins: [-2048.0, -2048.0, -64.0],
            world_maxs: [2048.0, 2048.0, 512.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: entity_lump.to_owned(),
            territory_links: vec![("axis_hq".to_owned(), "allies_hq".to_owned())],
            interior_lightmaps: Vec::new(),
            sun: Default::default(),
            probe_volume: None,
            command_map: None,
            tiles: Vec::new(),
            instances: Vec::new(),
            collision_brushes: Vec::new(),
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: vec![
                EgwTerritoryRegion {
                    id: "axis_hq".to_owned(),
                    name: "Axis HQ".to_owned(),
                    mins: [-1500.0, -512.0, -64.0],
                    maxs: [-500.0, 512.0, 512.0],
                    is_hq_team: Some("axis".to_owned()),
                },
                EgwTerritoryRegion {
                    id: "allies_hq".to_owned(),
                    name: "Allies HQ".to_owned(),
                    mins: [500.0, -512.0, -64.0],
                    maxs: [1500.0, 512.0, 512.0],
                    is_hq_team: Some("allies".to_owned()),
                },
            ],
            materials: Vec::new(),
            grass_layers: Vec::new(),
        };
        fs::write(
            maps_dir.join("rev_gate_valley.egw"),
            manifest.to_manifest_string().unwrap(),
        )
        .unwrap();

        let mut cfg = test_server_config();
        cfg.fs_basepath = root.clone();
        cfg.fs_homepath = root.clone();
        cfg.gametype = GT_WOLF_TERRITORY;
        let mut server = DedicatedServer::bind_with_hosts(
            cfg,
            Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
            Box::new(NativeVehicleGameHost::new()),
        )
        .expect("bind");
        server
            .load_map_by_name("rev_gate_valley")
            .expect("load territory map");

        let now = Instant::now();
        let c0 = make_active_native_client(0, "AxisScout", 47100, now);
        server.state.set_client_slot(0, c0);
        server.seed_initial_territory_sync_for_client(0);
        server
            .hosts
            .active_mut()
            .client_begin(0, &mut server.state)
            .expect("client_begin");

        // Typed direct lookup works without string encoding.
        let sync0 = server.state.territory_client_sync(0).expect("typed sync");
        assert!(sync0.supplied);
        assert!(sync0.preferred_spawn.is_some());

        // First dirty drain delivers slot 0; unchanged ticks yield an empty dirty list.
        let mut dirty = Vec::new();
        assert!(server.state.take_dirty_territory_client_syncs(&mut dirty));
        assert_eq!(dirty, vec![(0, sync0)]);

        let rev_before = server.territory_engine().unwrap().revision();
        server.tick_territory(50);
        assert_eq!(server.territory_engine().unwrap().revision(), rev_before);
        assert!(server.state.take_dirty_territory_client_syncs(&mut dirty));
        assert!(dirty.is_empty());

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn world_bounds_tracker_warns_and_kills_oob_player_in_dedicated_server() {
        use etgold_bsp::EGW_FORMAT_VERSION;

        let root =
            std::env::temp_dir().join(format!("etgold-server-world-bounds-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let maps_dir = root.join("etmain/maps");
        fs::create_dir_all(&maps_dir).unwrap();

        // Spawn point intentionally outside `[-512, 512]` playable XY bounds to trigger OOB timer.
        let entity_lump = concat!(
            "{\n\"classname\" \"worldspawn\"\n",
            "\"egw_bounds_mode\" \"out_of_bounds\"\n",
            "\"egw_bounds_mins\" \"-512 -512\"\n",
            "\"egw_bounds_maxs\" \"512 512\"\n",
            "\"egw_bounds_return_secs\" \"2\"\n}\n",
            "{\n\"classname\" \"team_CTF_redspawn\"\n\"origin\" \"900 0 64\"\n}\n",
        );
        let manifest = EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "bounded_valley".to_owned(),
            world_mins: [-2048.0, -2048.0, -64.0],
            world_maxs: [2048.0, 2048.0, 512.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: entity_lump.to_owned(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: Default::default(),
            probe_volume: None,
            command_map: None,
            tiles: Vec::new(),
            instances: Vec::new(),
            collision_brushes: Vec::new(),
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
            grass_layers: Vec::new(),
        };
        fs::write(
            maps_dir.join("bounded_valley.egw"),
            manifest.to_manifest_string().unwrap(),
        )
        .unwrap();

        let mut cfg = test_server_config();
        cfg.fs_basepath = root.clone();
        cfg.fs_homepath = root.clone();
        let mut server = DedicatedServer::bind_with_hosts(
            cfg,
            Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
            Box::new(NativeVehicleGameHost::new()),
        )
        .expect("bind");
        server
            .load_map_by_name("bounded_valley")
            .expect("load bounded map");

        let policy = server
            .world_bounds()
            .policy()
            .expect("parsed bounds policy");
        assert_eq!(policy.return_timeout_ms, 2_000);

        let now = Instant::now();
        let c0 = make_active_native_client(0, "BoundaryRunner", 47200, now);
        server.state.set_client_slot(0, c0);
        server
            .hosts
            .active_mut()
            .client_begin(0, &mut server.state)
            .expect("client_begin");
        assert!(server.hosts.active().client_player_state(0).stats[STAT_HEALTH] > 0);

        // First OOB tick emits a countdown warning.
        server.tick_world_bounds(500);
        assert!(
            client_queued_commands(server.state.clients[0].as_ref().unwrap())
                .iter()
                .any(|c| c.contains("Leaving playable area!"))
        );

        // Exceeding the 2s grace period kills the out-of-bounds player.
        server.tick_world_bounds(1_600);
        assert_eq!(
            server.hosts.active().client_player_state(0).stats[STAT_HEALTH],
            0
        );
        assert!(
            client_queued_commands(server.state.clients[0].as_ref().unwrap())
                .iter()
                .any(|c| c.contains("Killed: out of playable area"))
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn bots_addbot_kickbots_status_debug_and_oob_reporting() {
        let mut server = DedicatedServer::bind(test_server_config()).expect("bind server");
        let desc = MapDescriptor::classic("bot_oasis");
        server
            .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
            .expect("load map");

        // All core bot_* cvars are registered on startup.
        for name in [
            "bot_enable",
            "bot_minplayers",
            "bot_maxbots",
            "bot_difficulty",
            "bot_skill",
            "bot_fill_mode",
            "bot_sleep_when_empty",
            "bot_debug",
        ] {
            assert!(
                server.cvars().get(name).is_some(),
                "expected cvar '{name}' to be registered"
            );
        }

        let now = Instant::now();
        let add1 = server.execute_console_command("addbot axis medic Hans", now);
        assert!(add1.contains("Added bot 'Hans'"), "unexpected add1: {add1}");
        let add2 = server.execute_console_command("addbot allies engineer", now);
        assert!(add2.contains("Added bot"), "unexpected add2: {add2}");

        assert_eq!(server.bot_count(), 2);
        assert_eq!(server.human_client_count(), 0);
        assert_eq!(server.active_client_count(), 2);

        // OOB getinfo distinguishes total clients, humans (0), and bots (2).
        let info = server.state.build_info_response_info(Some("chal123"));
        assert_eq!(info.get("clients"), Some("2"));
        assert_eq!(info.get("g_humanplayers"), Some("0"));
        assert_eq!(info.get("bots"), Some("2"));

        // Console `status`, `bot_status`, and `bot_debug` report bots with ping 0 / BOT address.
        let status_out = server.execute_console_command("status", now);
        assert!(status_out.contains("Hans"));
        assert!(status_out.contains("BOT"));

        let bot_status = server.execute_console_command("bot_status", now);
        assert!(bot_status.contains("total=2"));
        assert!(bot_status.contains("Hans"));

        let debug_out = server.execute_console_command("bot_debug budgets|goals", now);
        assert!(debug_out.contains("bot_debug set to 0x3"));

        // Team-scoped and global `kickbots` cleanly remove bot slots.
        let kick_axis = server.execute_console_command("kickbots axis", now);
        assert!(kick_axis.contains("Kicked 1 bot(s)"));
        assert_eq!(server.bot_count(), 1);
        let kick_rest = server.execute_console_command("kickbots", now);
        assert!(kick_rest.contains("Kicked 1 bot(s)"));
        assert_eq!(server.bot_count(), 0);
        assert_eq!(server.active_client_count(), 0);
    }

    #[test]
    fn bots_sleep_when_empty_and_tick_usercmds_on_classic_map() {
        use etgold_bsp::EGW_FORMAT_VERSION;

        let entity_lump = concat!(
            "{\n\"classname\" \"worldspawn\"\n}\n",
            "{\n\"classname\" \"team_CTF_redspawn\"\n\"origin\" \"-512 0 64\"\n}\n",
            "{\n\"classname\" \"team_CTF_bluespawn\"\n\"origin\" \"512 0 64\"\n}\n",
            "{\n\"classname\" \"team_WOLF_checkpoint\"\n\"targetname\" \"flag_mid\"\n",
            "\"origin\" \"0 0 64\"\n}\n",
        );
        let manifest = EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "classic_bot_arena".to_owned(),
            world_mins: [-2048.0, -2048.0, -64.0],
            world_maxs: [2048.0, 2048.0, 512.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: entity_lump.to_owned(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: Default::default(),
            probe_volume: None,
            command_map: None,
            tiles: Vec::new(),
            instances: Vec::new(),
            collision_brushes: Vec::new(),
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
            grass_layers: Vec::new(),
        };
        let world = EgwCollisionWorld::from_manifest(&manifest, Vec::new());

        let mut server = DedicatedServer::bind(test_server_config()).expect("bind server");
        let desc = MapDescriptor::classic("classic_bot_arena");
        server
            .load_map_with_world(&desc, Box::new(world))
            .expect("load classic map");

        // Classic W:ET goal auto-discovery hooks into non-Territory map load (#162).
        let goals = server
            .bot_runtime()
            .classic_goals
            .as_ref()
            .expect("classic goals discovered on classic map");
        assert!(!goals.goals.is_empty(), "expected discovered classic goals");

        let mut now = Instant::now();
        let _ = server.execute_console_command("addbot axis soldier", now);
        let _ = server.execute_console_command("addbot allies medic", now);
        assert_eq!(server.bot_count(), 2);

        // Default `bot_sleep_when_empty 1` idles cleanly with 0 humans connected (#161).
        now += Duration::from_millis(50);
        server.tick(50, now).expect("hibernating tick");
        assert!(server.bot_runtime().scheduler.telemetry().hibernating);
        assert!(
            server
                .bot_runtime()
                .scheduler
                .telemetry()
                .total_hibernated_ticks
                >= 1
        );

        // Disabling `bot_sleep_when_empty` wakes bots and feeds synthesized UserCmds into pmove.
        let _ = server.execute_console_command("bot_sleep_when_empty 0", now);
        let initial_origin = server.hosts.active().client_player_state(0).origin;
        for _ in 0..20 {
            now += Duration::from_millis(50);
            server.tick(50, now).expect("active bot tick");
        }
        assert!(!server.bot_runtime().scheduler.telemetry().hibernating);
        let bot0 = server.state.clients[0].as_ref().expect("bot 0 slot");
        assert!(bot0.is_bot);
        assert!(bot0.last_raw_usercmd_time > 0, "bot UserCmd should tick");
        let final_origin = server.hosts.active().client_player_state(0).origin;
        assert!(
            final_origin.distance(initial_origin) > 1.0,
            "bot should move via bg_pmove (start={initial_origin:?}, end={final_origin:?})"
        );
    }

    #[test]
    fn bots_yield_slot_for_joining_human_when_server_is_full() {
        let mut cfg = test_server_config();
        cfg.max_clients = 2;
        let mut server = DedicatedServer::bind(cfg).expect("bind server");
        let mut desc = MapDescriptor::classic("full_bot_yield");
        desc.max_clients = 2;
        server
            .load_map_with_world(&desc, Box::new(IbspCollisionWorld::empty()))
            .expect("load map");

        let mut now = Instant::now();
        let _ = server.execute_console_command("addbot axis", now);
        let _ = server.execute_console_command("addbot allies", now);
        assert_eq!(server.bot_count(), 2);
        assert_eq!(server.active_client_count(), 2);

        // Connecting human on a full bot server evicts a bot instead of being rejected (#156).
        let mut client_cfg = NetClientConfig::default();
        client_cfg.userinfo.set("name", "HumanHero").unwrap();
        let mut client = NetClient::bind_ephemeral(client_cfg).expect("client");
        client.connect(server.local_addr()).expect("connect");

        for _ in 0..25 {
            now += Duration::from_millis(50);
            server.tick(50, now).expect("server tick");
            let _ = client.poll().expect("client poll");
            if server.human_client_count() == 1 {
                break;
            }
        }
        assert_eq!(server.human_client_count(), 1);
        assert_eq!(server.bot_count(), 1);
        assert_eq!(server.active_client_count(), 2);
    }

    #[test]
    fn bots_territory_director_navmesh_loading_and_vehicle_ai_hook() {
        use etgold_bsp::{
            EGW_FORMAT_VERSION, ENAV_FORMAT_VERSION, EgwTerritoryRegion, NAV_AREA_WALKABLE,
            NavPoly, NavTile,
        };

        let root = std::env::temp_dir().join(format!(
            "etgold-server-bots-territory-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let maps_dir = root.join("etmain/maps");
        fs::create_dir_all(&maps_dir).unwrap();

        let entity_lump = concat!(
            "{\n\"classname\" \"worldspawn\"\n}\n",
            "{\n\"classname\" \"team_CTF_redspawn\"\n\"origin\" \"-1800 0 64\"\n}\n",
            "{\n\"classname\" \"team_CTF_bluespawn\"\n\"origin\" \"1800 0 64\"\n}\n",
            "{\n\"classname\" \"territory_capture_point\"\n\"region_id\" \"mid\"\n",
            "\"point_name\" \"Bridge\"\n\"origin\" \"0 0 64\"\n\"radius\" \"256\"\n}\n",
            "{\n\"classname\" \"vehicle_spawn\"\n\"vehicle_type\" \"tank\"\n\"team\" \"axis\"\n",
            "\"origin\" \"-1600 0 32\"\n\"angle\" \"0\"\n}\n",
        );
        let manifest = EgwManifest {
            version: EGW_FORMAT_VERSION,
            name: "bot_territory_valley".to_owned(),
            world_mins: [-4096.0, -4096.0, -256.0],
            world_maxs: [4096.0, 4096.0, 1024.0],
            navmesh_path: Some("maps/bot_territory_valley.egwnav".to_owned()),
            grass_mask_path: None,
            entity_string: entity_lump.to_owned(),
            territory_links: vec![
                ("axis_hq".to_owned(), "mid".to_owned()),
                ("mid".to_owned(), "allies_hq".to_owned()),
            ],
            interior_lightmaps: Vec::new(),
            sun: Default::default(),
            probe_volume: None,
            command_map: None,
            tiles: Vec::new(),
            instances: Vec::new(),
            collision_brushes: Vec::new(),
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: vec![
                EgwTerritoryRegion {
                    id: "axis_hq".to_owned(),
                    name: "Axis HQ".to_owned(),
                    mins: [-3000.0, -512.0, -64.0],
                    maxs: [-1200.0, 512.0, 512.0],
                    is_hq_team: Some("axis".to_owned()),
                },
                EgwTerritoryRegion {
                    id: "mid".to_owned(),
                    name: "Mid Bridge".to_owned(),
                    mins: [-512.0, -512.0, -64.0],
                    maxs: [512.0, 512.0, 512.0],
                    is_hq_team: None,
                },
                EgwTerritoryRegion {
                    id: "allies_hq".to_owned(),
                    name: "Allies HQ".to_owned(),
                    mins: [1200.0, -512.0, -64.0],
                    maxs: [3000.0, 512.0, 512.0],
                    is_hq_team: Some("allies".to_owned()),
                },
            ],
            materials: Vec::new(),
            grass_layers: Vec::new(),
        };
        fs::write(
            maps_dir.join("bot_territory_valley.egw"),
            manifest.to_manifest_string().expect("serialize egw"),
        )
        .unwrap();

        let nav = EgwNavMesh {
            version: ENAV_FORMAT_VERSION,
            origin_xy: [-4096.0, -4096.0],
            tile_size: 8192.0,
            grid_dims: [1, 1],
            agent_radius: 18.0,
            agent_height: 72.0,
            agent_crouch_height: 48.0,
            max_step_height: 18.0,
            world_mins: Vec3::new(-4096.0, -4096.0, -64.0),
            world_maxs: Vec3::new(4096.0, 4096.0, 512.0),
            tiles: vec![NavTile {
                tx: 0,
                ty: 0,
                mins: Vec3::new(-2500.0, -512.0, 0.0),
                maxs: Vec3::new(2500.0, 512.0, 64.0),
                verts: vec![
                    Vec3::new(-2500.0, -512.0, 0.0),
                    Vec3::new(2500.0, -512.0, 0.0),
                    Vec3::new(2500.0, 512.0, 0.0),
                    Vec3::new(-2500.0, 512.0, 0.0),
                ],
                polys: vec![NavPoly {
                    verts: vec![0, 1, 2, 3],
                    mins: Vec3::new(-2500.0, -512.0, 0.0),
                    maxs: Vec3::new(2500.0, 512.0, 0.0),
                    center: Vec3::ZERO,
                    normal: Vec3::Z,
                    area_flags: NAV_AREA_WALKABLE,
                    clearance_radius: 128.0,
                    first_link: 0,
                    link_count: 0,
                }],
                links: Vec::new(),
            }],
            offmesh_links: Vec::new(),
        };
        fs::write(
            maps_dir.join("bot_territory_valley.egwnav"),
            nav.encode().expect("encode ENAV1"),
        )
        .unwrap();

        let mut cfg = test_server_config();
        cfg.fs_basepath = root.clone();
        cfg.fs_homepath = root.clone();
        let mut server = DedicatedServer::bind_with_hosts(
            cfg,
            Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
            Box::new(NativeVehicleGameHost::new()),
        )
        .expect("bind server");
        server
            .load_map_by_name("bot_territory_valley")
            .expect("load territory map");

        // Territory engine, ENAV1 navmesh, and NativeVehicleGameHost tank snapshot all wired.
        assert!(server.territory_engine.is_some());
        assert!(server.bot_runtime().classic_goals.is_none());
        assert_eq!(server.navmesh().map(EgwNavMesh::total_polys), Some(1));
        assert_eq!(
            server
                .hosts
                .active()
                .bot_vehicle_snapshots(&|_| false)
                .len(),
            1
        );

        let mut now = Instant::now();
        let _ = server.execute_console_command("bot_sleep_when_empty 0", now);
        let _ = server.execute_console_command("addbot axis engineer", now);
        let _ = server.execute_console_command("addbot allies medic", now);

        for _ in 0..25 {
            now += Duration::from_millis(50);
            server.tick(50, now).expect("territory bot tick");
        }
        assert!(server.bot_runtime().scheduler.telemetry().total_ticks >= 25);
        assert!(
            server.state.clients[0]
                .as_ref()
                .unwrap()
                .last_raw_usercmd_time
                > 0
        );
        assert!(
            server.state.clients[1]
                .as_ref()
                .unwrap()
                .last_raw_usercmd_time
                > 0
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn server_loads_custom_vehicle_toml_from_pk3_and_publishes_configstrings() {
        use etgold_net::{
            CS_VEHICLE_DEFS_BASE, CS_VEHICLE_DEFS_END, ET_VEHICLE, decode_entity_vehicle_def_id,
            decode_vehicle_def_configstrings,
        };
        use etgold_physics::{BUILTIN_TANK_VEHICLE_TOML, VehicleDefId, format_vehicle_def_hash};

        let jeep_toml = r#"
schema_version = 1
name = "jeep"
display_name = "Recon Jeep"
class = "wheeled"

[hull]
mins = [-76.0, -38.0, 0.0]
maxs = [76.0, 38.0, 68.0]
mass_kg = 1100.0
ground_clearance = 14.0
deck_height = 56.0
superstructure_half_length = 0.0

[handling]
max_forward_speed = 520.0
max_reverse_speed = 160.0
acceleration = 360.0
brake_decel = 480.0
rolling_drag = 1.2
lateral_grip = 8.5
turn_rate_deg_per_sec = 82.0
max_steer_angle_deg = 36.0
wheel_radius = 16.0
step_height = 20.0
max_climb_deg = 32.0

[suspension]
probes = [
    [52.0, 30.0],
    [52.0, -30.0],
    [-52.0, 30.0],
    [-52.0, -30.0],
]
sag = 6.0
travel = 12.0
droop = 10.0
damping = 0.4
tilt_rate = 11.0
body_pitch_per_g = 5.0
body_roll_per_g = 6.0

[health]
max_health = 180
default_respawn_ms = 20000

[health.damage_multipliers]
bullet = 0.4
explosive = 1.0
anti_tank = 1.5
satchel = 1.5
landmine = 1.5
airstrike = 1.0
artillery = 1.0
flamethrower = 0.8

[[seats]]
label = "Driver"
role = "driver"
attach_tag = "tag_seat_driver"
local_offset = [10.0, 14.0, 28.0]
eye_offset = [0.0, 0.0, 24.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = false
pitch_min_deg = -35.0
pitch_max_deg = 35.0
exit_local_offset = [10.0, 68.0, 0.0]

[[seats]]
label = "Rear MG"
role = "gunner"
attach_tag = "tag_seat_mg"
local_offset = [-36.0, 0.0, 36.0]
eye_offset = [0.0, 0.0, 28.0]
exposed = true
attached_to_turret = false
can_fire_personal_weapon = false
weapon_slot = "top_mg"
pitch_min_deg = -45.0
pitch_max_deg = 15.0
exit_local_offset = [-104.0, 0.0, 0.0]

[weapons.top_mg]
weapon_ref = "mg42"
pivot_offset = [-36.0, 0.0, 56.0]
muzzle_tag = "tag_muzzle_top_mg"
fire_interval_ms = 90
damage = 18
heat_per_shot = 10
cool_per_sec = 70.0
slew_deg_per_sec = 210.0

[render]
model_lod0 = "models/vehicles/jeep_lod0.glb"
model_lod1 = "models/vehicles/jeep_lod1.glb"
hull_node = "hull"
top_mg_node = "top_mg_mount"
wheel_nodes = ["wheel_fl", "wheel_fr", "wheel_rl", "wheel_rr"]
steerable_wheel_nodes = ["wheel_fl", "wheel_fr"]
"#;

        let root = std::env::temp_dir().join(format!(
            "etgold-server-custom-veh-def-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        let etmain = root.join("etmain");
        fs::create_dir_all(etmain.join("maps")).unwrap();
        fs::create_dir_all(etmain.join("vehicles")).unwrap();

        // Package `vehicles/jeep.vehicle.toml` in a `.pk3` and drop a malformed loose file to
        // verify graceful skipping and `sv_pure` referenced-pak tracking.
        write_stored_pk3_file(
            &etmain.join("custom_vehicles.pk3"),
            "vehicles/jeep.vehicle.toml",
            jeep_toml.as_bytes(),
        );
        fs::write(
            etmain.join("vehicles/broken.vehicle.toml"),
            b"schema_version = 999\nname = \"INVALID!\"\n",
        )
        .unwrap();

        let entity_string = concat!(
            "{\n\"classname\" \"worldspawn\"\n}\n",
            "{\n\"classname\" \"team_CTF_redspawn\"\n\"origin\" \"-200 0 32\"\n}\n",
            "{\n\"classname\" \"vehicle_spawn\"\n\"vehicle_type\" \"tank\"\n",
            "\"team\" \"axis\"\n\"origin\" \"0 0 16\"\n}\n",
            "{\n\"classname\" \"vehicle_spawn\"\n\"vehicle_type\" \"jeep\"\n",
            "\"team\" \"allies\"\n\"origin\" \"320 0 16\"\n}\n",
            "{\n\"classname\" \"vehicle_spawn\"\n\"vehicle_type\" \"ufo\"\n",
            "\"team\" \"axis\"\n\"origin\" \"600 0 16\"\n}\n",
        );
        let egw = EgwManifest {
            version: etgold_bsp::EGW_FORMAT_VERSION,
            name: "jeep_proving_ground".to_owned(),
            world_mins: [-1024.0, -1024.0, -64.0],
            world_maxs: [1024.0, 1024.0, 512.0],
            navmesh_path: None,
            grass_mask_path: None,
            entity_string: entity_string.to_owned(),
            territory_links: Vec::new(),
            interior_lightmaps: Vec::new(),
            sun: etgold_bsp::EgwSunLight::default(),
            probe_volume: None,
            command_map: None,
            tiles: Vec::new(),
            instances: Vec::new(),
            collision_brushes: Vec::new(),
            inline_models: Vec::new(),
            portal_areas: Vec::new(),
            bsp_prefabs: Vec::new(),
            territories: Vec::new(),
            materials: Vec::new(),
            grass_layers: Vec::new(),
        };
        fs::write(
            etmain.join("maps/jeep_proving_ground.egw"),
            egw.to_manifest_string().unwrap(),
        )
        .unwrap();

        let mut cfg = test_server_config();
        cfg.sv_pure = true;
        cfg.fs_basepath = root.clone();
        cfg.fs_homepath = root.clone();
        let mut server = DedicatedServer::bind_with_hosts(
            cfg,
            Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)),
            Box::new(NativeVehicleGameHost::new()),
        )
        .expect("bind server");
        server
            .load_map_by_name("jeep_proving_ground")
            .expect("load map");

        assert_eq!(server.mode(), EtGoldServerMode::Native);
        assert_eq!(
            server.vehicle_defs().id_by_name("jeep"),
            Some(VehicleDefId(VehicleDefId::FIRST_CUSTOM_ID))
        );
        assert!(server.vehicle_defs().id_by_name("broken").is_none());

        // CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END publishes active built-in `tank` (0) and
        // custom `jeep` (2) with exact VFS paths and canonical content hashes.
        let raw_slots: Vec<(u16, String)> = (CS_VEHICLE_DEFS_BASE..CS_VEHICLE_DEFS_END)
            .map(|idx| (idx, server.state.world.get_configstring(idx).to_owned()))
            .collect();
        let entries =
            decode_vehicle_def_configstrings(raw_slots.iter().map(|(i, s)| (*i, s.as_str())))
                .expect("decode vehicle def configstrings");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, VehicleDefId::TANK.0);
        assert_eq!(entries[0].name, "tank");
        assert_eq!(
            entries[0].content_hash,
            format_vehicle_def_hash(BUILTIN_TANK_VEHICLE_TOML)
        );
        assert_eq!(entries[1].id, VehicleDefId::FIRST_CUSTOM_ID);
        assert_eq!(entries[1].name, "jeep");
        assert_eq!(entries[1].vfs_path, "vehicles/jeep.vehicle.toml");
        assert_eq!(entries[1].content_hash, format_vehicle_def_hash(jeep_toml));

        // Reading `vehicles/jeep.vehicle.toml` from `custom_vehicles.pk3` registered it as a
        // `sv_pure` referenced pak in `CS_SYSTEMINFO`.
        let sysinfo = server.state.world.get_configstring(CS_SYSTEMINFO);
        assert!(
            sysinfo.contains("etmain/custom_vehicles"),
            "expected custom_vehicles.pk3 in sv_referencedPakNames, got: {sysinfo}"
        );

        // `NativeVehicleGameHost` spawned `tank` (id 0) and `jeep` (id 2), skipping unknown `ufo`.
        let vehicle_def_ids: Vec<u16> = server
            .hosts
            .active()
            .snapshot_entities()
            .iter()
            .filter(|e| e.e_type == ET_VEHICLE)
            .filter_map(decode_entity_vehicle_def_id)
            .collect();
        assert_eq!(
            vehicle_def_ids,
            vec![VehicleDefId::TANK.0, VehicleDefId::FIRST_CUSTOM_ID]
        );

        let _ = fs::remove_dir_all(&root);
    }
}
