//! Dedicated server engine (`DedicatedServer`): UDP loop, OOB & Netchan routing, Classic/Native
//! mode gating (#50), `sv_pure` verification, pk3 downloads, RCON, master heartbeats, and game
//! module hosting (#49).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};
use std::time::Instant;

use etgold_bsp::{BspMap, EgwHeightfieldTileData, EgwManifest};
use etgold_cvar::{BigInfoString, CmdArgs, CvarFlags, CvarRegistry, InfoString};
use etgold_net::{
    CS_SYSTEMINFO, DownloadMessage, ETGOLD_CLIENT_VERSION, ETGOLD_PROFILE_KEY, EtGoldServerMode,
    MAX_PACKETLEN, PROTOCOL_VERSION, SNAPFLAG_SERVERCOUNT, ServerOobRequest, Snapshot,
    StatusPlayer, UdpTransport, UdpTransportConfig, UserCmd, build_challenge_response,
    build_connect_response, build_info_response, build_oob_error_dialog, build_oob_print_reply,
    build_status_response, is_oob_packet, parse_client_message, parse_server_oob_packet,
    parse_userinfo_etgold, set_etgold_server_info,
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
    NATIVE_MAX_GENTITIES, ServerConfig, check_mixed_map_rotation,
};
use crate::error::ServerError;
use crate::fingerprint::FingerprintStore;
use crate::game_abi::{
    BuiltinClassicGameHost, GameEngineBridge, GameHost, NativeGameHost, qagame_library_name,
};
use crate::master::{MasterManager, RconGuard, RconVerdict};
use crate::pure::{ClientDownload, PureManifest, PureVerifyResult};
use crate::timing::{CommandTimingVerdict, NATIVE_PMOVE_MSEC, NATIVE_SV_FPS};
use crate::vehicles::NativeVehicleGameHost;
use crate::world::ServerWorld;

/// Upper bound on UDP datagrams processed per [`DedicatedServer::poll_network`] call so a flood
/// cannot starve simulation frames.
pub const MAX_DATAGRAMS_PER_FRAME: usize = 2048;
/// Maximum open file handles held concurrently by a game module (`MAX_FILE_HANDLES`).
const MAX_GAME_FILE_HANDLES: usize = 64;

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
            f32::from_le_bytes([
                bytes[off],
                bytes[off + 1],
                bytes[off + 2],
                bytes[off + 3],
            ])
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

/// Discover a native `qagame.mp.*` shared library for Classic maps from `config`.
///
/// Returns `(library_path, inferred_fs_game)` where `inferred_fs_game` is `Some("legacy")` when
/// `fs_game_explicit` is `false`, `config.fs_game` is still `"etmain"`, and `qagame` was found in
/// the standard ET:Legacy `legacy/` directory.
#[must_use]
pub fn discover_qagame_library(
    config: &ServerConfig,
    fs_game_explicit: bool,
) -> Option<(PathBuf, Option<String>)> {
    let lib_name = qagame_library_name();
    let check = |root: &Path, sub: &str| -> Option<PathBuf> {
        if root.as_os_str().is_empty() || sub.trim().is_empty() {
            return None;
        }
        let candidate = root.join(sub).join(lib_name);
        candidate.is_file().then_some(candidate)
    };

    // 1. Active `fs_game` directory (homepath overrides basepath).
    if let Some(p) = check(&config.fs_homepath, &config.fs_game)
        .or_else(|| check(&config.fs_basepath, &config.fs_game))
    {
        return Some((p, None));
    }

    // 2. Optional `fs_basegame` layer.
    if let Some(ref basegame) = config.fs_basegame
        && let Some(p) = check(&config.fs_homepath, basegame)
            .or_else(|| check(&config.fs_basepath, basegame))
    {
        return Some((p, None));
    }

    // 3. Standard ET:Legacy `legacy/` mod dir when operator did not pin `--fs-game`.
    if !fs_game_explicit
        && config.fs_game.eq_ignore_ascii_case("etmain")
        && let Some(p) = check(&config.fs_homepath, "legacy")
            .or_else(|| check(&config.fs_basepath, "legacy"))
    {
        return Some((p, Some("legacy".to_owned())));
    }

    // 4. Stock `etmain/` fallback if `fs_game` is a custom mod without its own binary.
    if !config.fs_game.eq_ignore_ascii_case("etmain")
        && let Some(p) = check(&config.fs_homepath, "etmain")
            .or_else(|| check(&config.fs_basepath, "etmain"))
    {
        return Some((p, None));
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
    vm_cvar_handles: Vec<String>,
    vm_cvar_index: HashMap<String, i32>,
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
        let _ = info.set("sv_maxclients", &self.effective_max_clients().to_string());
        let _ = info.set("g_gametype", &self.config.gametype.to_string());
        let _ = info.set("gamename", &self.config.fs_game);
        let _ = info.set(
            "version",
            &format!("ET Legacy v2.83.2 ETGold/{ETGOLD_CLIENT_VERSION}"),
        );
        let _ = info.set("sv_pure", if self.config.sv_pure { "1" } else { "0" });
        let _ = info.set(
            "sv_allowDownload",
            if self.config.sv_allow_download {
                "1"
            } else {
                "0"
            },
        );
        if self.config.advertise_etgold_info {
            let _ = set_etgold_server_info(&mut info, self.mode, self.config.etgold_min_version);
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
        info
    }

    fn sync_info_configstrings(&mut self) {
        let serverinfo = self.build_serverinfo().to_wire_string();
        let systeminfo = self.build_systeminfo().to_wire_string();
        self.world.set_configstring(0, &serverinfo);
        self.world.set_configstring(CS_SYSTEMINFO, &systeminfo);
    }

    fn build_info_response_info(&self, challenge: Option<&str>) -> InfoString {
        let mut info = InfoString::new();
        if let Some(ch) = challenge {
            let _ = info.set("challenge", ch);
        }
        let _ = info.set("protocol", &PROTOCOL_VERSION.to_string());
        let _ = info.set("hostname", &self.config.hostname);
        let _ = info.set("mapname", &self.world.map_name);
        let _ = info.set("clients", &self.active_client_count().to_string());
        let _ = info.set("sv_maxclients", &self.effective_max_clients().to_string());
        let _ = info.set("gametype", &self.config.gametype.to_string());
        let _ = info.set("game", &self.config.fs_game);
        // ET:Legacy clients (`CL_ServerInfoPacketCheck`) refuse to connect unless the
        // `infoResponse` carries `gamename` = GAMENAME_STRING ("et"), as `SVC_Info` sends.
        let _ = info.set("gamename", "et");
        let _ = info.set("pure", if self.config.sv_pure { "1" } else { "0" });
        let _ = info.set(
            "version",
            &format!("ET Legacy v2.83.2 ETGold/{ETGOLD_CLIENT_VERSION}"),
        );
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
        if self.cvars.get(&lower).is_none() {
            let _ = self.cvars.register(&lower, default_value, cvar_flags);
        } else if !cvar_flags.is_empty() {
            self.cvars.add_flags(&lower, cvar_flags);
        }
        let handle = if let Some(&h) = self.vm_cvar_index.get(&lower) {
            h
        } else {
            let h = (self.vm_cvar_handles.len() + 1) as i32;
            self.vm_cvar_handles.push(lower.clone());
            self.vm_cvar_index.insert(lower.clone(), h);
            h
        };
        if let Some(cv) = self.cvars.get(&lower) {
            (
                handle,
                cv.modification_count() as i32,
                cv.as_f32(),
                cv.as_i32(),
                cv.as_str().to_owned(),
            )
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
        let _ = self.cvars.force_set(name, value);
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
            for client in self.clients.iter_mut().flatten() {
                if matches!(
                    client.state,
                    ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active
                ) {
                    let _ = client.queue_server_command(text);
                }
            }
        } else if let Some(Some(client)) = self.clients.get_mut(client_num as usize) {
            let _ = client.queue_server_command(text);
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
            let norm_ext = (!dirs_only).then(|| {
                ext_opt.map(|e| {
                    let lower = e.trim().to_ascii_lowercase();
                    if lower.starts_with('.') {
                        lower
                    } else {
                        format!(".{lower}")
                    }
                })
            }).flatten();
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
                    .or_else(|_| self.vfs.read_discoverable_bytes(&format!("maps/{stem}.egw")))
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
                    0 => *cursor as i64,     // FS_SEEK_CUR
                    1 => data.len() as i64,  // FS_SEEK_END
                    2 => 0,                  // FS_SEEK_SET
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
            tracing::debug!(filename = trimmed, "G_REGISTERTAG: .tag file not found in VFS");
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
        let transport = UdpTransport::bind(config.bind_addr, UdpTransportConfig::default())?;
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
        let (effective_etgold_message, msg_warn) = config.resolved_etgold_required_message();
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

        let master = MasterManager::from_hostnames(&config.master_servers);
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
            vm_cvar_handles: Vec::new(),
            vm_cvar_index: HashMap::new(),
            fatal_game_error: None,
        };
        state.sync_info_configstrings();

        Ok(Self {
            transport,
            state,
            challenges: ChallengeTable::new(),
            master,
            rcon_guard: RconGuard::new(),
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
        let classic_game: Box<dyn GameHost> =
            if let Some((path, inferred_fs_game)) = discover_qagame_library(&config, false) {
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
            is_egw_world: self.state.vfs.exists_discoverable(&format!("maps/{name}.egw")),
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
                    for dgram in client.drop_with_reason(
                        "Server switched to a map with fewer player slots",
                        now,
                    ) {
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
        self.state
            .pure_manifest
            .refresh_referenced_from_vfs(&self.state.vfs);
        self.state.sync_info_configstrings();

        // Re-register surviving clients with the newly initialized game host (matching
        // `SV_SpawnServer` `GAME_CLIENT_CONNECT(..., firstTime = false)`).
        for slot_idx in surviving_slots {
            match self
                .hosts
                .active_mut()
                .client_connect(slot_idx as i32, false, false, &mut self.state)
            {
                Ok(None) => {}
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
        self.send_client_messages();

        for (target, pkt) in self.master.poll_due(now) {
            let _ = self.transport.send_to(&pkt, target);
        }

        self.frame_count = self.frame_count.wrapping_add(1);
        Ok(())
    }

    /// Execute a console / RCON command string on the server, returning human-readable output.
    pub fn execute_console_command(&mut self, line: &str, now: Instant) -> String {
        let trimmed = line.trim();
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
            let mut kicked = Vec::new();
            for slot in self.state.clients.iter_mut() {
                if let Some(c) = slot.as_mut()
                    && (c.name().eq_ignore_ascii_case(target) || c.client_num.to_string() == target)
                {
                    let addr = c.addr;
                    let name = c.name().to_owned();
                    let dgrams = c.drop_with_reason("was kicked", now);
                    for d in dgrams {
                        let _ = self.transport.send_to(&d, addr);
                    }
                    kicked.push(name);
                }
            }
            if kicked.is_empty() {
                return format!("Player '{target}' is not on the server.\n");
            }
            return format!("Kicked: {}\n", kicked.join(", "));
        }
        if (cmd.eq_ignore_ascii_case("map") || cmd.eq_ignore_ascii_case("devmap"))
            && args.argc() >= 2
        {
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
            if self.state.cvars.get(&name).is_none() {
                let _ = self.state.cvars.register(&name, &value, CvarFlags::empty());
            } else {
                let _ = self.state.cvars.force_set(&name, &value);
            }
            return format!("\"{name}\" set to \"{value}\"\n");
        }
        if cmd.eq_ignore_ascii_case("vstr") && args.argc() >= 2 {
            let name = args.argv(1);
            if let Some(val) = self.state.cvars.get_str(name).map(str::to_owned) {
                self.state.send_console_command(0, &val);
                return String::new();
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
                self.state.send_console_command(0, &next_cmd);
                return String::new();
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
            Ok(false) => format!("Unknown command \"{cmd}\"\n"),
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
        for slot in self.state.clients.iter_mut() {
            if let Some(client) = slot.as_mut()
                && matches!(
                    client.state,
                    ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active
                )
            {
                let addr = client.addr;
                let dgrams = client.drop_with_reason("Server quit", now);
                for d in dgrams {
                    let _ = self.transport.send_to(&d, addr);
                }
            }
        }
        if self.game_initialized {
            self.hosts.active_mut().shutdown(false, &mut self.state);
            self.game_initialized = false;
        }
        let open_handles: Vec<i32> = self.state.open_files.keys().copied().collect();
        for handle in open_handles {
            self.state.fs_close(handle);
        }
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
                let info = self.state.build_info_response_info(challenge.as_deref());
                let reply = build_info_response(&info);
                let _ = self.transport.send_to(&reply, from);
            }
            ServerOobRequest::GetStatus { challenge } => {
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
                        let output = self.execute_console_command(&command, now);
                        let reply = build_oob_print_reply(&output);
                        let _ = self.transport.send_to(&reply, from);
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

        // 2. Verify challenge token.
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

        // 4. Parse client `qport`.
        let qport = userinfo
            .get("qport")
            .and_then(|v| v.trim().parse::<i32>().ok())
            .map(|v| v as u16)
            .unwrap_or(0);

        // 5. Reuse existing slot for same `(addr, qport)` or allocate a free slot.
        let max_clients = self.state.effective_max_clients();
        let existing_slot = self
            .state
            .clients
            .iter()
            .take(max_clients)
            .position(|slot| {
                slot.as_ref()
                    .is_some_and(|c| c.addr == from && c.netchan.qport == qport)
            });
        let slot_idx = match existing_slot {
            Some(idx) => idx,
            None => {
                match self
                    .state
                    .clients
                    .iter()
                    .take(max_clients)
                    .position(|slot| {
                        slot.as_ref()
                            .is_none_or(|c| c.state == ClientSlotState::Free)
                    }) {
                    Some(idx) => idx,
                    None => {
                        let reply = build_oob_print_reply("Server is full.\n");
                        let _ = self.transport.send_to(&reply, from);
                        return;
                    }
                }
            }
        };

        // Server-owned `ip` key required by `qagame` (`SV_UserinfoChanged`); overwrite any
        // client-supplied value so clients cannot spoof their address.
        let _ = userinfo.set("ip", &from.to_string());

        let mut client =
            ServerClient::new_connected(slot_idx, from, qport, challenge, userinfo, now);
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
        {
            let Some(client) = self.state.clients[slot_idx].as_mut() else {
                return;
            };
            client.reliable_acknowledge = msg.reliable_acknowledge;
            client.delta_message = if msg.delta_move {
                msg.message_acknowledge
            } else {
                -1
            };
            client.force_no_delta = !msg.delta_move;
            client.last_server_id = msg.server_id;

            let mut raw_iter = msg.reliable_command_bytes.into_iter();
            for (seq, cmd) in msg.reliable_commands {
                let raw = raw_iter
                    .next()
                    .map(|(_, bytes)| bytes)
                    .unwrap_or_else(|| cmd.as_bytes().to_vec());
                if client.record_client_command(seq, raw) {
                    new_commands.push(cmd);
                }
            }
        }

        // Send initial gamestate if not yet sent (or if client echoed a stale server_id).
        if !gamestate_already_sent || msg.server_id != self.state.server_id {
            self.send_gamestate_to_client(slot_idx);
        }

        for cmd in new_commands {
            self.execute_client_command(slot_idx, &cmd, now);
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

    fn send_gamestate_to_client(&mut self, slot_idx: usize) {
        let (addr, dgrams) = {
            let Some(client) = self.state.clients[slot_idx].as_mut() else {
                return;
            };
            let gs = self.state.world.build_gamestate(
                slot_idx as i32,
                client.reliable_sequence,
                self.state.checksum_feed,
            );
            let dgrams = match client.build_outbound_datagrams(
                Some(&gs),
                None,
                None,
                self.state.world.baselines(),
            ) {
                Ok(d) => d,
                Err(err) => {
                    tracing::warn!(client_num = slot_idx, %err, "failed to build gamestate datagrams");
                    Vec::new()
                }
            };
            (client.addr, dgrams)
        };
        for d in dgrams {
            let _ = self.transport.send_to(&d, addr);
        }
    }

    fn execute_client_command(&mut self, slot_idx: usize, raw_cmd: &str, now: Instant) {
        let args = CmdArgs::tokenize(raw_cmd);
        let cmd = args.argv(0);
        if cmd.is_empty() {
            return;
        }

        if cmd.eq_ignore_ascii_case("disconnect") {
            let _ = self
                .hosts
                .active_mut()
                .client_disconnect(slot_idx as i32, &mut self.state);
            if let Some(client) = self.state.clients[slot_idx].as_mut() {
                client.state = ClientSlotState::Zombie;
                client.zombie_since = Some(now);
                client.download = None;
            }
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

        if cmd.eq_ignore_ascii_case("userinfo") && args.argc() >= 2 {
            let mut new_info = InfoString::parse(args.argv(1));
            if let Some(client) = self.state.clients[slot_idx].as_mut() {
                let _ = new_info.set("ip", &client.addr.to_string());
                client.userinfo = new_info;
                client.etgold_info = parse_userinfo_etgold(&client.userinfo);
            }
            let _ = self
                .hosts
                .active_mut()
                .client_userinfo_changed(slot_idx as i32, &mut self.state);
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
            }
            return;
        }

        if cmd.eq_ignore_ascii_case("stopdl") || cmd.eq_ignore_ascii_case("donedl") {
            if let Some(client) = self.state.clients[slot_idx].as_mut() {
                client.download = None;
            }
            if cmd.eq_ignore_ascii_case("donedl") {
                self.send_gamestate_to_client(slot_idx);
            }
            return;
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
            let _ = self
                .hosts
                .active_mut()
                .client_disconnect(slot_idx as i32, &mut self.state);
            if let Some(Some(client)) = self.state.clients.get_mut(slot_idx) {
                let addr = client.addr;
                let dgrams = client.drop_with_reason(&reason, now);
                for d in dgrams {
                    let _ = self.transport.send_to(&d, addr);
                }
            }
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
            match self
                .hosts
                .active_mut()
                .client_connect(slot_idx as i32, false, false, &mut self.state)
            {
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
        while let Some(cmd) = self.state.pending_console_cmds.pop_front() {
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

    fn send_client_messages(&mut self) {
        let baselines: BTreeMap<u16, _> = self.state.world.baselines().clone();

        for slot_idx in 0..self.state.clients.len() {
            let Some(client) = self.state.clients[slot_idx].as_mut() else {
                continue;
            };
            if !matches!(
                client.state,
                ClientSlotState::Primed | ClientSlotState::Active
            ) {
                continue;
            }

            let dl_msg: Option<DownloadMessage> = client
                .download
                .as_mut()
                .and_then(ClientDownload::next_message);

            let snap = if client.state == ClientSlotState::Active && dl_msg.is_none() {
                let ps = self.hosts.active().client_player_state(slot_idx as i32);
                let leaf = self.state.world.collision().point_leafnum(ps.origin);
                let area = self.state.world.collision().leaf_area(leaf);
                let mut area_mask = vec![0u8; MAX_MAP_AREA_BYTES];
                let mask_len = self
                    .state
                    .world
                    .collision()
                    .write_area_bits(area, &mut area_mask);
                area_mask.truncate(mask_len.max(1));

                let visible_entities = self.hosts.active().snapshot_entities_for_client(
                    slot_idx as i32,
                    ps.origin,
                    self.state.world.collision(),
                );

                Some(Snapshot {
                    server_time: self.state.level_time_ms,
                    message_num: client.netchan.outgoing_sequence,
                    delta_num: -1,
                    snap_flags: self.state.snap_flag_server_bit,
                    area_mask,
                    player_state: ps,
                    entities: visible_entities,
                    server_command_num: client.reliable_sequence,
                    valid: true,
                })
            } else {
                None
            };

            if dl_msg.is_none()
                && snap.is_none()
                && client.reliable_sent == client.reliable_sequence
            {
                continue;
            }

            let addr = client.addr;
            let debug_info = (self.frame_count % 20 == 0).then(|| {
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
            match client.build_outbound_datagrams(None, dl_msg.as_ref(), snap, &baselines) {
                Ok(dgrams) => {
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
                            dgrams = dgrams.len(),
                            "snapshot heartbeat"
                        );
                    }
                    for d in dgrams {
                        let _ = self.transport.send_to(&d, addr);
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        client_num = slot_idx,
                        %addr,
                        %err,
                        "failed to build outbound snapshot datagrams"
                    );
                }
            }
        }
    }
}

fn ext_matches_ci(ext_opt: Option<&str>, target: &str) -> bool {
    ext_opt.is_none()
        || ext_opt
            .is_some_and(|e| e.trim().trim_start_matches('.').eq_ignore_ascii_case(target))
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
fn direct_stem<'a>(normalized_path: &'a str, dir_prefix: &str, ext_suffix: &str) -> Option<&'a str> {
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
        "g_gametype",
        &config.gametype.to_string(),
        CvarFlags::SERVERINFO | CvarFlags::LATCH,
    );
    let _ = cvars.register("sv_fps", &config.sv_fps.to_string(), CvarFlags::SYSTEMINFO);
    let _ = cvars.register(
        "sv_pure",
        if config.sv_pure { "1" } else { "0" },
        CvarFlags::SYSTEMINFO,
    );
    let _ = cvars.register(
        "fs_game",
        &config.fs_game,
        CvarFlags::SYSTEMINFO | CvarFlags::INIT,
    );
    let _ = cvars.register("mapname", "", CvarFlags::SERVERINFO | CvarFlags::ROM);
    let _ = cvars.register("sv_serverid", "1", CvarFlags::SYSTEMINFO | CvarFlags::ROM);
    let _ = cvars.register(
        "version",
        &format!("ET Legacy v2.83.2 linux-x86_64 ETGold/{ETGOLD_CLIENT_VERSION}"),
        CvarFlags::SERVERINFO | CvarFlags::ROM,
    );
    let _ = cvars.register(
        "protocol",
        &PROTOCOL_VERSION.to_string(),
        CvarFlags::SERVERINFO | CvarFlags::ROM,
    );
    let _ = cvars.register("dedicated", "2", CvarFlags::INIT);
    let _ = cvars.register("gamename", &config.fs_game, CvarFlags::SERVERINFO | CvarFlags::ROM);
    let _ = cvars.register(
        "sv_etgoldRequiredMessage",
        effective_etgold_msg,
        CvarFlags::ARCHIVE,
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
    use std::time::Duration;

    use etgold_net::{
        ClientEvent, ConnectionState, ETGOLD_USERINFO_KEY, NetClient, NetClientConfig, OobPacket,
        ServerPrint, UdpTransport, UdpTransportConfig, build_connect_packet, build_getchallenge,
        build_getinfo, build_rcon, client_etgold_userinfo, parse_challenge_response,
        parse_info_response, parse_oob_packet,
    };

    use super::*;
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

        // 4. Connect WITH `etgold` key -> accepted (`connectResponse`).
        let mut etgold_info = legacy_info;
        etgold_info
            .set(ETGOLD_USERINFO_KEY, &client_etgold_userinfo())
            .unwrap();
        let etgold_connect = build_connect_packet(&etgold_info).unwrap();
        raw_client.send_to(&etgold_connect, server_addr).unwrap();
        server.tick(50, now).unwrap();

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
        let root = std::env::temp_dir().join(format!(
            "etgold-server-egw-mapvote-{}",
            std::process::id()
        ));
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
}
