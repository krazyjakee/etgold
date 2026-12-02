//! Dedicated server engine (`DedicatedServer`): UDP loop, OOB & Netchan routing, Classic/Native
//! mode gating (#50), `sv_pure` verification, pk3 downloads, RCON, master heartbeats, and game
//! module hosting (#49).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::SocketAddr;
use std::time::Instant;

use etgold_bsp::{BspMap, EgwHeightfieldTileData, EgwManifest};
use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry, InfoString};
use etgold_net::{
    CS_SYSTEMINFO, DownloadMessage, ETGOLD_CLIENT_VERSION, ETGOLD_PROFILE_KEY, EtGoldServerMode,
    MAX_PACKETLEN, PROTOCOL_VERSION, SNAPFLAG_SERVERCOUNT, ServerOobRequest, Snapshot,
    StatusPlayer, UdpTransport, UdpTransportConfig, UserCmd, build_challenge_response,
    build_connect_response, build_info_response, build_oob_error_dialog, build_oob_print_reply,
    build_status_response, is_oob_packet, parse_client_message, parse_server_oob_packet,
    parse_userinfo_etgold, set_etgold_server_info,
};
use etgold_physics::{
    CollisionWorld, EgwCollisionWorld, EgwHeightfieldData, IbspCollisionWorld, MAX_MAP_AREA_BYTES,
    TraceResult,
};
use etgold_vfs::{Vfs, VfsConfig};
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
use crate::game_abi::{BuiltinClassicGameHost, GameEngineBridge, GameHost};
use crate::master::{MasterManager, RconGuard, RconVerdict};
use crate::pure::{ClientDownload, PureManifest, PureVerifyResult};
use crate::timing::{CommandTimingVerdict, NATIVE_PMOVE_MSEC, NATIVE_SV_FPS};
use crate::world::ServerWorld;

/// Upper bound on UDP datagrams processed per [`DedicatedServer::poll_network`] call so a flood
/// cannot starve simulation frames.
pub const MAX_DATAGRAMS_PER_FRAME: usize = 2048;
/// Maximum open read-only VFS handles held concurrently by a game module (`MAX_FILE_HANDLES`).
const MAX_GAME_FILE_HANDLES: usize = 64;

/// Active read-only VFS file cursor opened by the game module via `G_FS_FOPEN_FILE`.
#[derive(Debug)]
struct OpenVfsFile {
    data: Vec<u8>,
    cursor: usize,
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
    checksum_feed: i32,
    level_time_ms: i32,
    started_at: Instant,
    cmd_args: CmdArgs,
    pending_console_cmds: VecDeque<String>,
    pending_drops: Vec<(usize, String)>,
    open_files: HashMap<i32, OpenVfsFile>,
    next_file_handle: i32,
    fatal_game_error: Option<String>,
}

impl ServerState {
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

    fn build_systeminfo(&self) -> InfoString {
        let mut info = InfoString::new();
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

    fn cvar_set(&mut self, name: &str, value: &str) {
        let _ = self.cvars.force_set(name, value);
    }

    fn cvar_integer(&self, name: &str) -> i32 {
        self.cvars.get_i32(name).unwrap_or(0)
    }

    fn cvar_string(&self, name: &str) -> String {
        self.cvars.get_str(name).unwrap_or_default().to_owned()
    }

    fn argc(&self) -> usize {
        self.cmd_args.argc()
    }

    fn argv(&self, index: usize) -> String {
        self.cmd_args.argv(index).to_owned()
    }

    fn send_console_command(&mut self, _exec_when: i32, text: &str) {
        let trimmed = text.trim();
        if !trimmed.is_empty() && self.pending_console_cmds.len() < 256 {
            self.pending_console_cmds.push_back(trimmed.to_owned());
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
            self.send_server_command(-1, &cmd);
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
        let ext_opt = (!ext.trim().is_empty()).then_some(ext);
        self.vfs.list_files(dir, ext_opt).unwrap_or_default()
    }

    fn fs_open_read(&mut self, path: &str) -> Option<(i32, i32)> {
        if self.open_files.len() >= MAX_GAME_FILE_HANDLES {
            return None;
        }
        let data = self.vfs.read_bytes(path).ok()?;
        let len = i32::try_from(data.len()).ok()?;
        let handle = self.next_file_handle;
        self.next_file_handle = self.next_file_handle.wrapping_add(1).max(1);
        self.open_files
            .insert(handle, OpenVfsFile { data, cursor: 0 });
        Some((handle, len))
    }

    fn fs_read(&mut self, handle: i32, len: usize) -> Vec<u8> {
        let Some(file) = self.open_files.get_mut(&handle) else {
            return Vec::new();
        };
        let remaining = file.data.len().saturating_sub(file.cursor);
        let take = remaining.min(len);
        let start = file.cursor;
        file.cursor += take;
        file.data[start..start + take].to_vec()
    }

    fn fs_close(&mut self, handle: i32) {
        self.open_files.remove(&handle);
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
    game: Box<dyn GameHost>,
    rx_buf: Vec<u8>,
    frame_count: u64,
    shutting_down: bool,
}

impl DedicatedServer {
    /// Bind the UDP socket, mount the VFS, validate startup configuration (including #50
    /// `sv_etgoldRequiredMessage` and mixed Classic/Native rotation warnings), and initialize a
    /// [`DedicatedServer`] with the provided [`GameHost`].
    pub fn bind_with_game(
        mut config: ServerConfig,
        game: Box<dyn GameHost>,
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
            if vfs.exists(&format!("maps/{}.egw", map.name)) {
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
            checksum_feed,
            level_time_ms: 0,
            started_at: Instant::now(),
            cmd_args: CmdArgs::tokenize(""),
            pending_console_cmds: VecDeque::new(),
            pending_drops: Vec::new(),
            open_files: HashMap::new(),
            next_file_handle: 1,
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
            game,
            rx_buf: vec![0u8; MAX_PACKETLEN * 2],
            frame_count: 0,
            shutting_down: false,
        })
    }

    /// Bind a [`DedicatedServer`] using the built-in pure-Rust [`BuiltinClassicGameHost`].
    pub fn bind(config: ServerConfig) -> Result<Self, ServerError> {
        Self::bind_with_game(config, Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)))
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
            is_egw_world: self.state.vfs.exists(&format!("maps/{name}.egw")),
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
        if descriptor.is_egw_world || self.state.vfs.exists(&egw_path) {
            let manifest = EgwManifest::load_from_vfs(&self.state.vfs, &descriptor.name)
                .map_err(|err| ServerError::Config(err.to_string()))?;
            let mut tile_data = Vec::with_capacity(manifest.tiles.len());
            for tile in &manifest.tiles {
                let bytes = self.state.vfs.read_bytes(&tile.height_path)?;
                let decoded = EgwHeightfieldTileData::decode_ehf(&bytes)
                    .map_err(|err| ServerError::Config(err.to_string()))?;
                tile_data.push(EgwHeightfieldData::new(tile.clone(), decoded));
            }
            let world = EgwCollisionWorld::from_manifest(&manifest, tile_data);
            let mut egw_desc = descriptor.clone();
            egw_desc.is_egw_world = true;
            return self.load_map_with_world(&egw_desc, Box::new(world));
        }

        let map_path = format!("maps/{}.bsp", descriptor.name);
        let raw_bytes = self
            .state
            .vfs
            .read_bytes(&map_path)
            .map_err(|_| ServerError::MapNotFound(descriptor.name.clone()))?;
        let bsp = BspMap::parse(&raw_bytes)?;
        let raw_entities = extract_raw_entity_lump(&raw_bytes, &bsp);
        let world = IbspCollisionWorld::from_bsp(&bsp, raw_entities);
        self.load_map_with_world(descriptor, Box::new(world))
    }

    /// Load a map using an explicit [`CollisionWorld`] (useful for unit/integration tests and
    /// future ETGold World `.egw` loaders), enforcing all #50 mode-gating transitions.
    pub fn load_map_with_world(
        &mut self,
        descriptor: &MapDescriptor,
        collision: Box<dyn CollisionWorld>,
    ) -> Result<(), ServerError> {
        let now = Instant::now();
        let prev_mode = self.state.mode;
        let next_mode = descriptor.required_mode();

        // Shut down previous map cleanly in the game module.
        if self.state.server_id > 1 || self.state.world.map_name != "empty" {
            self.game.shutdown(false, &mut self.state);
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

        self.state.mode = next_mode;
        self.state.server_id = self.state.server_id.wrapping_add(1).max(1);
        self.state.checksum_feed = self
            .state
            .checksum_feed
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223)
            ^ self.state.server_id;
        self.state.level_time_ms = 0;
        self.state.fatal_game_error = None;
        self.state.world.replace_map(&descriptor.name, collision);

        // Resize client table if entering Native mode with higher max_clients.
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
        if self.state.clients.len() < target_slots {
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
        for client in self.state.clients.iter_mut().flatten() {
            if matches!(
                client.state,
                ClientSlotState::Connected | ClientSlotState::Primed | ClientSlotState::Active
            ) {
                client.reset_for_map_change();
            }
        }

        self.game
            .init(0, self.state.checksum_feed, false, &mut self.state)?;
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
        self.game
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
        if cmd.eq_ignore_ascii_case("map") && args.argc() >= 2 {
            let map_name = args.argv(1).to_owned();
            let desc = self.map_descriptor(&map_name);
            return match self.load_map_from_vfs(&desc) {
                Ok(()) => format!("Loaded map {map_name}\n"),
                Err(err) => format!("Failed to load map {map_name}: {err}\n"),
            };
        }
        if cmd.eq_ignore_ascii_case("quit") {
            self.shutdown(now);
            return "Server shutting down.\n".to_owned();
        }
        if cmd.eq_ignore_ascii_case("set") && args.argc() >= 3 {
            let name = args.argv(1).to_owned();
            let value = args.args_from(2);
            let _ = self.state.cvars.force_set(&name, &value);
            return format!("\"{name}\" set to \"{value}\"\n");
        }

        // Delegate to game host console command handler.
        self.state.cmd_args = args;
        match self.game.console_command(&mut self.state) {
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
        self.game.shutdown(false, &mut self.state);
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

    fn handle_direct_connect(&mut self, userinfo: InfoString, from: SocketAddr, now: Instant) {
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

        let mut client =
            ServerClient::new_connected(slot_idx, from, qport, challenge, userinfo, now);
        client.pure_verified = !self.state.config.sv_pure;
        self.state.clients[slot_idx] = Some(client);

        // Ask the game module whether this client may join (`GAME_CLIENT_CONNECT`).
        match self.game.client_connect(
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
                Ok(None) | Err(_) => return,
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

            for (seq, cmd) in msg.reliable_commands {
                if client.record_client_command(seq, cmd.clone()) {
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
                    let _ = self.game.client_begin(slot_idx as i32, &mut self.state);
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
                    let _ = self.game.client_think(slot_idx as i32, &mut self.state);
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
            let dgrams = client
                .build_outbound_datagrams(Some(&gs), None, None, self.state.world.baselines())
                .unwrap_or_default();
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
                .game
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
            let new_info = InfoString::parse(args.argv(1));
            if let Some(client) = self.state.clients[slot_idx].as_mut() {
                client.userinfo = new_info;
                client.etgold_info = parse_userinfo_etgold(&client.userinfo);
            }
            let _ = self
                .game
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
        let _ = self.game.client_command(slot_idx as i32, &mut self.state);
    }

    fn process_pending_drops(&mut self, now: Instant) {
        let drops = std::mem::take(&mut self.state.pending_drops);
        for (slot_idx, reason) in drops {
            let _ = self
                .game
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

    fn process_pending_console_commands(&mut self, now: Instant) {
        while let Some(cmd) = self.state.pending_console_cmds.pop_front() {
            let _ = self.execute_console_command(&cmd, now);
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
            .map(|c| self.game.client_player_state(c.client_num as i32))
            .collect();
        let entities = self.game.snapshot_entities();
        self.demo_buffer.push_frame(ServerDemoFrame {
            server_time_ms: self.state.level_time_ms,
            players,
            entities,
        });
    }

    fn send_client_messages(&mut self) {
        let all_entities = self.game.snapshot_entities();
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
                let ps = self.game.client_player_state(slot_idx as i32);
                let leaf = self.state.world.collision().point_leafnum(ps.origin);
                let area = self.state.world.collision().leaf_area(leaf);
                let mut area_mask = vec![0u8; MAX_MAP_AREA_BYTES];
                let mask_len = self
                    .state
                    .world
                    .collision()
                    .write_area_bits(area, &mut area_mask);
                area_mask.truncate(mask_len.max(1));

                let visible_entities = all_entities
                    .iter()
                    .copied()
                    .filter(|e| {
                        e.number != slot_idx as i32
                            && self
                                .state
                                .world
                                .collision()
                                .in_pvs(ps.origin, e.pos.tr_base)
                    })
                    .collect();

                Some(Snapshot {
                    server_time: self.state.level_time_ms,
                    message_num: client.netchan.outgoing_sequence,
                    delta_num: -1,
                    snap_flags: if (self.state.server_id & 1) != 0 {
                        SNAPFLAG_SERVERCOUNT
                    } else {
                        0
                    },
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
            if let Ok(dgrams) =
                client.build_outbound_datagrams(None, dl_msg.as_ref(), snap, &baselines)
            {
                for d in dgrams {
                    let _ = self.transport.send_to(&d, addr);
                }
            }
        }
    }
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
}
