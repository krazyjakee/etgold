//! Dedicated server engine (`DedicatedServer`): UDP loop, OOB & Netchan routing, Classic/Native
//! mode gating, `sv_pure` verification, pk3 downloads, RCON, master heartbeats, and game
//! module hosting.

mod bots_bridge;
mod console;
mod engine_bridge;
mod io_helpers;
mod map_load;
mod net_loop;
mod snapshots;
mod territory_bridge;
#[cfg(test)]
mod tests;
mod xpsave;

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use etgold_bsp::{EgwManifest, EgwNavMesh};
use etgold_cvar::{CmdArgs, CvarFlags, CvarRegistry};
use etgold_net::{
    ClientMessage, EtGoldServerMode, MAX_BATCH_SIZE, MAX_MSGLEN, MAX_PACKETLEN, MsgWriter,
    Snapshot, UdpTransport, UdpTransportConfig,
};
use etgold_physics::VehicleDefRegistry;
use etgold_quicdl::QuicDlServer;
use etgold_vfs::{Vfs, VfsConfig};
use glam::Vec3;

use crate::anticheat::{
    AdminReviewState, DEFAULT_DEMO_BUFFER_MAX_BYTES, DemoPlayerPose, RollingDemoBuffer,
    SuspicionTracker,
};
use crate::bots::omnibot_compat::BotEngine;
use crate::bots::{BotCvarOverrides, BotDebugPublisher, BotRuntime};
use crate::challenge::ChallengeTable;
use crate::client::ClientSlotState;
use crate::config::{
    MapDescriptor, NATIVE_MAX_CLIENTS, NATIVE_MAX_GENTITIES, ServerConfig, check_mixed_map_rotation,
};
use crate::error::ServerError;
use crate::fingerprint::{
    DEFAULT_MAX_FINGERPRINT_RECORDS, DEFAULT_RETENTION_DAYS, FingerprintMatcher,
    FingerprintPersistWorker, FingerprintStore, PRIVACY_DISCLOSURE_NOTICE,
};
use crate::game_abi::{BuiltinClassicGameHost, GameEngineBridge, GameHost, NativeGameHost};
use crate::interest::{
    DEFAULT_CELL_SIZE, FAR_ENTITY_DISTANCE, InterestEngine, ObserverView, QuantizedSoundOrigin,
    TrackedEntity,
};
use crate::map_load_cache::{DiscoverableMapsCache, InfoBroadcastCoalescer};
use crate::master::{MasterManager, OobQueryLimiter, RconGuard};
use crate::pure::{DownloadRateLimiter, PureManifest};
use crate::quicdl::{QuicDlPlayer, ServerQuicDlPolicy};
use crate::territory::{
    ExpandedFireteamManager, PlayerPresence, TerritoryEngine, TerritorySpawnChoice,
};
use crate::vehicles::{LoadedVehicleDefs, NativeVehicleGameHost};
use crate::vote::CallVoteManager;
use crate::world::ServerWorld;
use crate::world_bounds::{BoundsPlayerObservation, WorldBoundsTracker};
use crate::xpsave::{
    DEFAULT_MAX_XPSAVE_RECORDS, DEFAULT_XPSAVE_EXPIRY_SECS, XpSavePersistWorker, XpSaveStore,
};

use engine_bridge::{
    GameHostPair, OobReplyCache, ServerState, register_server_cvars, sync_server_config_cvar,
};
pub use io_helpers::discover_qagame_library;
use snapshots::{ClassicPvsJob, EntryPvsCache, NativeTxJob, ReadyClient, TxWorkItem};

/// Upper bound on UDP datagrams processed per [`DedicatedServer::poll_network`] call so a flood
/// cannot starve simulation frames (scaled up dynamically with `max_clients`).
pub const MAX_DATAGRAMS_PER_FRAME: usize = 2048;
/// Maximum number of entities included in a Classic Protocol 84 snapshot (`MAX_SNAPSHOT_ENTITIES`).
pub const MAX_SNAPSHOT_ENTITIES: usize = 256;
/// Maximum open file handles held concurrently by a game module (`MAX_FILE_HANDLES`).
const MAX_GAME_FILE_HANDLES: usize = 64;
/// Maximum sound samples cached via `G_REGISTERSOUND` per map.
const MAX_REGISTERED_SOUNDS: usize = 512;
/// Maximum nested `vstr` expansion depth before aborting to prevent infinite loops.
const MAX_VSTR_DEPTH: usize = 16;
/// Maximum text payload bytes per OOB `print\n` RCON reply chunk (`4 + 6 + 1290 = 1300` bytes).
const MAX_RCON_CHUNK_BYTES: usize = 1290;
/// Defensive byte cap on captured `G_PRINT` output during a single RCON invocation.
const MAX_RCON_REDIRECT_BYTES: usize = 65_536;
/// Minimum interval between broadcasting a client's `userinfo` changes to `qagame`.
const USERINFO_MIN_INTERVAL: Duration = Duration::from_secs(1);
/// Minimum interval between chat (`say`/`say_team`/`say_buddy`) commands per client.
const SAY_MIN_INTERVAL: Duration = Duration::from_millis(250);
/// Minimum interval between `/report` commands per client.
const REPORT_MIN_INTERVAL: Duration = Duration::from_secs(10);
/// Minimum interval between retransmitting full `svc_gamestate` payloads on stale `server_id`.
const GAMESTATE_RESEND_INTERVAL: Duration = Duration::from_secs(1);
/// Maximum spatial interest query radius in Native mode (Quake units).
const DEFAULT_NATIVE_VIEW_DISTANCE: f32 = FAR_ENTITY_DISTANCE * 4.0;
/// Bounded channel capacity for non-blocking `FS_APPEND_SYNC` background file appends.
const ASYNC_APPEND_CHANNEL_CAPACITY: usize = 4096;
/// Evidence clip capture window in milliseconds (30 seconds).
const DEFAULT_EVIDENCE_CLIP_WINDOW_MS: i32 = 30_000;
/// Interval between periodic passive fingerprint evaluations per active client.
const FINGERPRINT_EVAL_INTERVAL: Duration = Duration::from_secs(30);
/// Maximum number of active clients evaluated per tick by `periodic_fingerprint_maintenance` so
/// bursts never stall the simulation loop.
const MAX_FINGERPRINT_EVALS_PER_TICK: usize = 2;
/// Interval between periodic expired-record purges on [`FingerprintStore`].
const FINGERPRINT_PURGE_INTERVAL: Duration = Duration::from_secs(300);
/// Interval between periodic XP save crash-recovery checkpoints and expired-record purges.
const XPSAVE_MAINTENANCE_INTERVAL: Duration = Duration::from_secs(60);
/// Default fingerprint ban duration in days when omitted from `fp_ban`.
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

/// Complete Protocol 84 / ETGold dedicated server (`etgold-ded` engine).
pub struct DedicatedServer {
    transport: UdpTransport,
    /// Client-hosted matches use the built-in Native game on both BSP and EGW maps.
    client_hosted: bool,
    state: ServerState,
    challenges: ChallengeTable,
    master: MasterManager,
    rcon_guard: RconGuard,
    oob_limiter: OobQueryLimiter,
    interest_engine: InterestEngine,
    callvote: CallVoteManager,
    /// The current map supplied `timelimit`. Discard it on a full map change only.
    arena_timelimit: bool,
    territory_engine: Option<TerritoryEngine>,
    /// Standalone fireteam manager used on Native maps without an active Territory engine.
    standalone_fireteams: ExpandedFireteamManager,
    /// Human client slots that explicitly left/disbanded their squad and should not be auto-added
    /// until they join/create a fireteam or switch teams.
    fireteam_opted_out: HashSet<usize>,
    /// Level timestamp of the last periodic human+bot auto-squad pass.
    last_auto_squad_ms: i32,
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
    bot_debug: BotDebugPublisher,
    suspicion: SuspicionTracker,
    demo_buffer: RollingDemoBuffer,
    admin_review: AdminReviewState,
    pb_host: crate::punkbuster::PunkBusterServerHost,
    fingerprints: FingerprintStore,
    fingerprint_matcher: FingerprintMatcher,
    fingerprint_store_path: Option<PathBuf>,
    fingerprint_persist_worker: Option<FingerprintPersistWorker>,
    fingerprint_eval_cursor: usize,
    last_fingerprint_purge_at: Instant,
    xpsave: XpSaveStore,
    xpsave_store_path: Option<PathBuf>,
    xpsave_persist_worker: Option<XpSavePersistWorker>,
    last_xpsave_maintenance_at: Instant,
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
    /// Reusable scratch buffer for diffing `quicdl_players` without per-tick allocation.
    quicdl_players_scratch: Vec<QuicDlPlayer>,
    /// `server_id` whose pure manifest [`Self::quicdl_policy`] serves.
    quicdl_server_id: Option<i32>,
    rx_batch_bufs: Vec<Vec<u8>>,
    rx_batch_meta: Vec<(usize, SocketAddr)>,
    reassembled_buf: Vec<u8>,
    client_msg_scratch: ClientMessage,
    client_new_commands_scratch: Vec<String>,
    demo_players_scratch: Vec<DemoPlayerPose>,
    visible_enemies_scratch: Vec<i32>,
    pvs_entries_scratch: Vec<EntryPvsCache>,
    pvs_leaves_scratch: Vec<(i32, i32)>,
    snap_ready_indices_scratch: Vec<usize>,
    ready_clients_scratch: Vec<ReadyClient>,
    snapshots_scratch: Vec<Option<Snapshot>>,
    classic_pvs_jobs_scratch: Vec<ClassicPvsJob>,
    tx_jobs_scratch: Vec<TxWorkItem>,
    native_tx_jobs_scratch: Vec<NativeTxJob>,
    observer_views_scratch: Vec<ObserverView>,
    tracked_entities_scratch: Vec<TrackedEntity>,
    bot_bridge_scratch: bots_bridge::BotBridgeScratch,
    frame_count: u64,
    last_slow_tick: Option<Instant>,
    shutting_down: bool,
}

impl DedicatedServer {
    /// Bind the UDP socket, mount the VFS, validate startup configuration (including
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

        let mut cvars = CvarRegistry::new();
        register_server_cvars(
            &mut cvars,
            &config,
            crate::config::DEFAULT_ETGOLD_REQUIRED_MESSAGE,
        );
        let mut bot_runtime = BotRuntime::new();
        bot_runtime.register_cvars(&mut cvars);

        // Apply all CLI `+set*` cvars into `CvarRegistry` before `GAME_INIT` and sync `ServerConfig`
        // so arbitrary mod cvars and engine settings take effect immediately.
        let initial_cvars = config.initial_cvars.clone();
        let mut rotation_set_by_initial_cvars = false;
        let mut bot_cvar_overrides = BotCvarOverrides::default();
        for (name, value, raw_flags) in &initial_cvars {
            let extra_flags = CvarFlags::from_bits_truncate(*raw_flags);
            let _ = cvars.force_set(name, value);
            if !extra_flags.is_empty() {
                cvars.add_flags(name, extra_flags);
            }
            bot_cvar_overrides.mark(name);
            let _ = sync_server_config_cvar(&mut config, name, value);
            if name.eq_ignore_ascii_case("sv_cheats") {
                cvars.set_cheats_enabled(value.trim() != "0");
            } else if name.eq_ignore_ascii_case("sv_mapRotation") {
                rotation_set_by_initial_cvars = true;
            }
        }
        if rotation_set_by_initial_cvars {
            let names: Vec<String> = config.map_rotation.iter().map(|m| m.name.clone()).collect();
            config.map_rotation = names
                .into_iter()
                .map(|name| config.descriptor_for_map(name, false, false))
                .collect();
        }

        // Rotation entries that ship as ETGold World maps are Native whatever the operator wrote.
        for map in &mut config.map_rotation {
            if vfs.exists_discoverable(&format!("maps/{}.egw", map.name)) {
                map.is_egw_world = true;
                map.max_entities = map.max_entities.max(NATIVE_MAX_GENTITIES);
            }
        }

        let mut startup_warnings = Vec::new();
        let (effective_etgold_message, msg_warn) = config.resolved_etgold_required_message();
        if let Some(warning) = msg_warn {
            tracing::warn!("{warning}");
            startup_warnings.push(warning);
        }
        let _ = cvars.force_set("sv_etgoldRequiredMessage", &effective_etgold_message);
        if let Some(rot_warn) = check_mixed_map_rotation(&config.map_rotation) {
            tracing::warn!("{rot_warn}");
            startup_warnings.push(rot_warn);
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

        let xpsave_enabled = cvars.get_i32("sv_xpSave").unwrap_or(1) != 0;
        let xpsave_max_age_secs = cvars
            .get_str("sv_xpSaveMaxAge")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(DEFAULT_XPSAVE_EXPIRY_SECS);
        let now_epoch = io_helpers::current_unix_epoch_secs();
        let (xpsave, xpsave_store_path) = if config.fs_homepath.as_os_str().is_empty() {
            (
                XpSaveStore::with_capacity(xpsave_max_age_secs, DEFAULT_MAX_XPSAVE_RECORDS),
                None,
            )
        } else {
            let path = XpSaveStore::default_store_path(&config.fs_homepath);
            let store = XpSaveStore::load_or_default(
                &path,
                xpsave_max_age_secs,
                DEFAULT_MAX_XPSAVE_RECORDS,
                now_epoch,
            );
            (store, Some(path))
        };

        let interest_threads = thread::available_parallelism().map_or(1, |n| n.get().clamp(1, 16));
        let now = Instant::now();

        let bot_engine = cvars
            .get_str("bot_engine")
            .map_or(BotEngine::Auto, BotEngine::parse);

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
            flat_baselines_raw: Vec::new(),
            oob_cache: OobReplyCache {
                dirty: true,
                ..OobReplyCache::default()
            },
            async_log_writer: None,
            fingerprint_enabled,
            fingerprint_auto_kick,
            xpsave_enabled,
            xpsave_max_age_secs,
            xpsave_cvars_dirty: false,
            demo_cvars_dirty: false,
            bot_cvars_dirty: true,
            bot_engine,
            bot_cvar_overrides,
            pure_manifest,
            mode: initial_mode,
            egw_max_clients: None,
            scenario: None,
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
            pending_pb_stat_reports: Vec::new(),
            bot_observer_inbox: Default::default(),
        };
        state.sync_info_configstrings();

        let mut pb_host = crate::punkbuster::PunkBusterServerHost::new(state.config.sv_punkbuster);
        let pb_roots: Vec<&std::path::Path> = [
            state.config.fs_homepath.as_path(),
            state.config.fs_basepath.as_path(),
        ]
        .into_iter()
        .filter(|p| !p.as_os_str().is_empty())
        .collect();
        pb_host.refresh_discovery(&pb_roots);

        Ok(Self {
            transport,
            client_hosted: false,
            state,
            challenges: ChallengeTable::new(),
            master,
            rcon_guard: RconGuard::new(),
            oob_limiter: OobQueryLimiter::default(),
            interest_engine: InterestEngine::new(DEFAULT_CELL_SIZE, interest_threads),
            callvote: CallVoteManager::default(),
            arena_timelimit: false,
            territory_engine: None,
            standalone_fireteams: ExpandedFireteamManager::new(),
            fireteam_opted_out: HashSet::new(),
            last_auto_squad_ms: 0,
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
            bot_debug: BotDebugPublisher::new(),
            suspicion: SuspicionTracker::default(),
            demo_buffer,
            admin_review: AdminReviewState::new(),
            pb_host,
            fingerprints,
            fingerprint_matcher,
            fingerprint_store_path,
            fingerprint_persist_worker: None,
            fingerprint_eval_cursor: 0,
            last_fingerprint_purge_at: now,
            xpsave,
            xpsave_store_path,
            xpsave_persist_worker: None,
            last_xpsave_maintenance_at: now,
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
            quicdl_players_scratch: Vec::new(),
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
            pvs_entries_scratch: Vec::with_capacity(256),
            pvs_leaves_scratch: Vec::with_capacity(512),
            snap_ready_indices_scratch: Vec::with_capacity(max_slots),
            ready_clients_scratch: Vec::with_capacity(max_slots),
            snapshots_scratch: Vec::with_capacity(max_slots),
            classic_pvs_jobs_scratch: Vec::with_capacity(max_slots),
            tx_jobs_scratch: Vec::with_capacity(max_slots),
            native_tx_jobs_scratch: Vec::with_capacity(max_slots),
            observer_views_scratch: Vec::with_capacity(max_slots),
            tracked_entities_scratch: Vec::with_capacity(256),
            bot_bridge_scratch: bots_bridge::BotBridgeScratch::with_player_capacity(max_slots),
            frame_count: 0,
            last_slow_tick: None,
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

    /// Bind an in-process match. Never auto-load external game libraries into the client
    /// or serve files from the player's installation. Only Internet hosts accept public peers.
    pub fn bind_hosted(mut config: ServerConfig) -> Result<Self, ServerError> {
        config.sv_allow_download = false;
        config.sv_quic_download = false;
        let mut server =
            Self::bind_with_game(config, Box::new(BuiltinClassicGameHost::new(Vec3::ZERO)))?;
        server.client_hosted = true;
        Ok(server)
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

    /// Effective ASCII rejection/disconnect message for legacy clients.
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

    /// Active playable-area boundary enforcement tracker for the current map.
    #[must_use]
    pub const fn world_bounds(&self) -> &WorldBoundsTracker {
        &self.world_bounds
    }

    /// Number of connected/primed/active clients (`O(1)` incremental count).
    #[must_use]
    pub const fn active_client_count(&self) -> usize {
        self.state.active_client_count()
    }

    /// Number of active server-hosted bots.
    #[must_use]
    pub const fn bot_count(&self) -> usize {
        self.state.active_bot_count()
    }

    /// Number of active human (non-bot) clients.
    #[must_use]
    pub const fn human_client_count(&self) -> usize {
        self.state.human_client_count()
    }

    /// Read-only access to the server's native Bot AI runtime coordinator.
    #[must_use]
    pub const fn bot_runtime(&self) -> &BotRuntime {
        &self.bot_runtime
    }

    /// Configured bot backend selection (`bot_engine`: `auto` | `native` | `omnibot`).
    #[must_use]
    pub const fn bot_engine(&self) -> BotEngine {
        self.state.bot_engine
    }

    /// Active `ENAV1` navigation mesh for the current map, if loaded.
    #[must_use]
    pub fn navmesh(&self) -> Option<&EgwNavMesh> {
        self.state.world.navmesh()
    }

    /// Active data-driven [`VehicleDefRegistry`] loaded from VFS for the current map.
    #[must_use]
    pub fn vehicle_defs(&self) -> &VehicleDefRegistry {
        &self.state.vehicle_defs.registry
    }

    /// Override or inject an `ENAV1` navigation mesh for the current map.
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

    /// Server-side cheat detection tracker (flag-for-review only, never auto-bans).
    #[must_use]
    pub const fn suspicion(&self) -> &SuspicionTracker {
        &self.suspicion
    }

    /// Rolling server demo ring buffer for report/flag evidence clips.
    #[must_use]
    pub const fn demo_buffer(&self) -> &RollingDemoBuffer {
        &self.demo_buffer
    }

    /// Admin review console state (first-person spectate, flagged queue, clips).
    #[must_use]
    pub const fn admin_review(&self) -> &AdminReviewState {
        &self.admin_review
    }

    /// Per-server passive player fingerprint store.
    #[must_use]
    pub const fn fingerprints(&self) -> &FingerprintStore {
        &self.fingerprints
    }

    /// Built-in server-side XP save store (24-hour disconnect expiration by default).
    #[must_use]
    pub const fn xpsave(&self) -> &XpSaveStore {
        &self.xpsave
    }

    /// Mutable access to the built-in XP save store.
    pub fn xpsave_mut(&mut self) -> &mut XpSaveStore {
        &mut self.xpsave
    }

    /// Active server-side callvote manager (scaled vote-kick).
    #[must_use]
    pub const fn callvote(&self) -> &CallVoteManager {
        &self.callvote
    }

    /// Active Territory / Frontline / Conquest state machine for `.egw` territory maps.
    #[must_use]
    pub fn territory_engine(&self) -> Option<&TerritoryEngine> {
        self.territory_engine.as_ref()
    }

    /// Mutable access to the active [`TerritoryEngine`].
    pub fn territory_engine_mut(&mut self) -> Option<&mut TerritoryEngine> {
        self.territory_engine.as_mut()
    }

    /// Privacy disclosure notice surfaced to players when fingerprinting is enabled.
    #[must_use]
    pub const fn privacy_notice(&self) -> Option<&'static str> {
        if self.state.fingerprint_enabled {
            Some(PRIVACY_DISCLOSURE_NOTICE)
        } else {
            None
        }
    }

    /// Most recent routed spatial sound cues (exact if visible, quantized if occluded) for
    /// `slot_idx`.
    #[must_use]
    pub fn last_routed_sounds(&self, slot_idx: usize) -> &[QuantizedSoundOrigin] {
        self.state
            .clients
            .get(slot_idx)
            .and_then(Option::as_ref)
            .map_or(&[], |c| c.routed_sounds.as_slice())
    }

    /// Drain incoming UDP datagrams (bounded and scaled by `max_clients`), process OOB and
    /// sequenced client messages, step the game frame, evaluate combat suspicion/votes, emit
    /// snapshots/downloads, and send due master heartbeats.
    pub fn tick(&mut self, dt_ms: i32, now: Instant) -> Result<(), ServerError> {
        if self.shutting_down {
            return Ok(());
        }

        let tick_start = Instant::now();
        self.sync_runtime_cvars_if_dirty();
        self.poll_network(now);
        self.process_pending_drops(now);
        self.process_pending_console_commands(now);

        self.state.level_time_ms = self.state.level_time_ms.saturating_add(dt_ms.max(0));
        if let Some(restart_at) = self.restart_time_ms
            && self.state.level_time_ms >= restart_at
        {
            self.restart_time_ms = None;
            if self.territory_intermission {
                // Honor an intermission map vote (`g_intermissionVotedMap`, #193) before falling
                // back to `nextmap` / `map_restart 0`.
                let voted = self
                    .state
                    .cvars
                    .get_str("g_intermissionVotedMap")
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if let Some(map) = voted {
                    let _ = self.state.cvars.force_set("g_intermissionVotedMap", "");
                    let out = self.execute_console_command(&format!("map {map}"), now);
                    tracing::info!(
                        map = %map,
                        output = %out.trim(),
                        "territory intermission over: voted map"
                    );
                }
                if self.territory_intermission {
                    // g_main.c:ExitLevel: `vstr nextmap` (the server's `nextmap` runs the cvar,
                    // else the configured map rotation); `map_restart 0` (back to warmup) when
                    // that loads no map, as `CheckExitRules` does after a failed `ExitLevel`.
                    let has_next = self
                        .state
                        .cvars
                        .get_str("nextmap")
                        .is_some_and(|v| !v.trim().is_empty())
                        || !self.state.config.map_rotation.is_empty();
                    if has_next {
                        let out = self.execute_console_command("nextmap", now);
                        tracing::info!(output = %out.trim(), "territory intermission over: nextmap");
                    }
                }
                if self.territory_intermission {
                    let _ = self.execute_console_command("map_restart 0", now);
                }
            } else {
                self.perform_map_restart(now)?;
            }
        }
        let bots_start = Instant::now();
        self.tick_bots(dt_ms, now);
        let game_start = Instant::now();
        self.hosts
            .active_mut()
            .run_frame(self.state.level_time_ms, &mut self.state)?;
        for report in self.state.pending_pb_stat_reports.drain(..) {
            self.pb_host.on_stat_report(report);
        }
        self.drain_and_evaluate_combat_events();
        self.tick_territory(dt_ms);
        self.tick_world_bounds(dt_ms);
        if self.callvote.is_active() {
            let active = self.state.active_client_count();
            self.callvote
                .tick(self.state.level_time_ms, active, &mut self.state);
        }
        self.process_pending_drops(now);

        // Passive suspicion decay and Native `P`/`omnibot_playing` serverinfo sync once per second.
        if self.frame_count.is_multiple_of(20) {
            self.suspicion.decay_all(self.state.level_time_ms);
            self.sync_native_serverinfo_status();
        }
        self.periodic_fingerprint_maintenance(now);
        self.periodic_xpsave_maintenance(now);

        self.expire_zombies_and_timeouts(now);
        self.sync_quicdl_policy();

        let snapshots_start = Instant::now();
        // Fetch entity snapshots ONCE per tick:
        // - In Native mode, `tracked_entities()` feeds both demo recording and `InterestEngine`
        //   without double-serializing via `snapshot_entities_with_meta()` (falling back only if
        //   the active host returns no tracked entities).
        // - In Classic mode, `snapshot_entities_with_meta()` feeds both demo recording and PVS
        //   snapshot assembly.
        let has_snapshot_clients = self.state.clients.iter().flatten().any(|c| {
            !c.is_bot
                && matches!(c.state, ClientSlotState::Primed | ClientSlotState::Active)
                && !c.has_unsent_fragments()
        });
        let need_demo = self.demo_buffer.is_enabled() && self.state.active_client_count() > 0;
        if self.state.mode == EtGoldServerMode::Native {
            let mut tracked = std::mem::take(&mut self.tracked_entities_scratch);
            if need_demo || has_snapshot_clients {
                self.hosts.active().tracked_entities_into(&mut tracked);
            } else {
                tracked.clear();
            }
            let snapshot_entries = if tracked.is_empty() && (need_demo || has_snapshot_clients) {
                self.hosts.active().snapshot_entities_with_meta()
            } else {
                Vec::new()
            };
            if need_demo {
                if !tracked.is_empty() {
                    self.record_demo_frame_from_tracked(&tracked);
                } else {
                    self.record_demo_frame(&snapshot_entries);
                }
            }
            self.send_client_messages_with_entries(
                now,
                &snapshot_entries,
                (!tracked.is_empty()).then_some(tracked.as_slice()),
            );
            self.tracked_entities_scratch = tracked;
        } else {
            let snapshot_entries = if need_demo || has_snapshot_clients {
                self.hosts.active().snapshot_entities_with_meta()
            } else {
                Vec::new()
            };
            if need_demo {
                self.record_demo_frame(&snapshot_entries);
            }
            self.send_client_messages_with_entries(now, &snapshot_entries, None);
        }

        self.sync_master_if_dirty();
        for (target, pkt) in self.master.poll_due(now) {
            let _ = self.transport.send_to(&pkt, target);
        }

        let elapsed = tick_start.elapsed();
        let budget = Duration::from_secs(1) / self.state.config.sv_fps.max(1);
        if elapsed > budget
            && self
                .last_slow_tick
                .is_none_or(|last| last.elapsed() >= Duration::from_secs(5))
        {
            self.last_slow_tick = Some(tick_start);
            let ai = self.bot_runtime.scheduler.telemetry();
            tracing::warn!(
                map = self.map_name(),
                bots = self.bot_runtime.manager.bot_count(),
                tick_ms = elapsed.as_secs_f64() * 1000.,
                budget_ms = budget.as_secs_f64() * 1000.,
                input_ms = (bots_start - tick_start).as_secs_f64() * 1000.,
                bots_ms = (game_start - bots_start).as_secs_f64() * 1000.,
                game_ms = (snapshots_start - game_start).as_secs_f64() * 1000.,
                snapshots_ms = snapshots_start.elapsed().as_secs_f64() * 1000.,
                path_queue = ai.path_queue_depth,
                expansions = ai.astar_expansions_used,
                "server tick exceeded frame budget"
            );
        }
        self.frame_count = self.frame_count.wrapping_add(1);
        Ok(())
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
        self.persist_xpsave();
        self.flush_xpsave_persistence();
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
}
