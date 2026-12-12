//! Bevy-free Protocol 84 & ETGold dedicated server crate (`etgold-server`).
//!
//! Provides:
//! - Classic Protocol 84 dedicated server compatible with ET 2.60b, ET:Legacy, and ETGold clients
//!   (#49), including `sv_pure` pak verification, `.pk3` downloads, RCON, master heartbeats,
//!   `CollisionWorld` integration, and native `qagame.mp.*` ABI hosting (`dllEntry`/`vmMain` +
//!   ET:Legacy `vm_ext.h`).
//! - Native-mode gating at map load, `[err_dialog]` legacy-client rejection with
//!   `sv_etgoldRequiredMessage` validation, Classic → Native `disconnect`, and mixed-rotation
//!   startup warnings (#50).
//! - Spatial + line-of-sight interest management, priority accumulator, MTU byte budgeting,
//!   parallel visibility workers, forced 20 Hz / `pmove_fixed 1` / `pmove_msec 8`, and command
//!   timing / speedhack / antiwarp guards (#51).
//! - Server-side cheat detection suspicion signals, rolling server demo buffer with incident
//!   evidence clips, admin review tools, and passive server-side player fingerprinting with
//!   keyed-hash shared ban lists (#55).

pub mod anticheat;
pub mod bots;
pub mod challenge;
pub mod client;
pub mod config;
pub mod error;
pub mod fingerprint;
pub mod game_abi;
pub mod interest;
pub mod map_load_cache;
pub mod master;
pub mod objectives;
mod persistence;
pub mod punkbuster;
pub mod pure;
mod quicdl;
pub mod server;
pub mod territory;
pub mod timing;
pub mod vehicles;
pub mod vote;
pub mod world;
pub mod world_bounds;
pub mod xpsave;

pub use anticheat::{
    AIM_SNAP_THRESHOLD_DEG, AdminReviewState, DEFAULT_DEMO_BUFFER_FRAMES,
    DEFAULT_DEMO_BUFFER_MAX_BYTES, DEFAULT_DEMO_KEYFRAME_INTERVAL, DEFAULT_SUSPICION_DECAY_PER_SEC,
    DEFAULT_SUSPICION_FLAG_THRESHOLD, DemoEntityPose, DemoPlayerPose, EvidenceClip,
    FlaggedPlayerEntry, MAX_ADMIN_CLIPS, MIN_STAT_SAMPLE_SHOTS, PlayerSuspicionProfile,
    RollingDemoBuffer, STAT_ANOMALY_COOLDOWN_MS, SUBHUMAN_REACTION_MS, ServerCombatBaseline,
    ServerDemoFrame, SuspicionEvent, SuspicionSignalKind, SuspicionTracker,
    scaled_votekick_threshold, suspicion_scaled_votekick_threshold,
};
pub use bots::{
    AreaCostWeights, BOT_STATUS_PING_MS, BOT_USERINFO_FLAG_KEY, BotAgent, BotClass, BotCommand,
    BotConfig, BotDifficulty, BotLocomotionObservation, BotLocomotionState, BotManager,
    BotMatchPhase, BotQuotaPlan, BotStuckDetector, BotTeam, BotTickInput, BotTickOutput,
    BotVitalDecision, BotVitalInput, BotVitalState, DEFAULT_BOT_DIFFICULTY, DEFAULT_BOT_MAXBOTS,
    DEFAULT_BOT_MINPLAYERS, DEFAULT_BOT_NAMES, DEFAULT_INFANTRY_CLEARANCE,
    DEFAULT_MAX_PATH_EXPANSIONS, DEFAULT_NAV_SNAP_DISTANCE, DEFAULT_VEHICLE_CLEARANCE,
    DOOR_ACTIVATE_RADIUS, DynamicGateKind, DynamicNavState, LocalObstacle, LocomotionStepResult,
    MAX_BOT_SLOTS, MEDIC_APPROACH_RADIUS, NavPath, NavWaypoint, OFFMESH_REACH_RADIUS,
    POST_REVIVE_GRACE_MS, PathFilter, QuotaApplyResult, SPRINT_RESUME_STAMINA_MS,
    SPRINT_STOP_STAMINA_MS, STUCK_TIER1_MS, STUCK_TIER2_MS, STUCK_TIER3_KILL_MS, SpawnedBotSlot,
    StuckRecoveryAction, TAPOUT_REINFORCE_WINDOW_MS, WATER_SURFACE_AIR_THRESHOLD_MS,
    WAYPOINT_REACH_RADIUS, allocate_bot_name, build_bot_userinfo, compute_quota_plan,
    find_nearest_passable_poly, find_path, find_path_allowing_partial, is_bot_userinfo,
    look_angles_to, parse_bot_command, sanitize_bot_name, weapon_can_fire_underwater,
};
pub use challenge::{CHALLENGE_MIN_INTERVAL, CHALLENGE_TTL, ChallengeTable, MAX_CHALLENGES};
pub use client::{
    ClientSlotState, DEFAULT_CLIENT_RATE_BPS, MAX_UNBOUNDED_CLIENT_RATE_BPS, MIN_CLIENT_RATE_BPS,
    ServerClient, detect_client_profile, parse_client_rate,
};
pub use config::{
    CLASSIC_MAX_CLIENTS, CLASSIC_MAX_GAMETYPE, CLASSIC_MAX_GENTITIES, DEFAULT_DEDICATED,
    DEFAULT_ETGOLD_REQUIRED_MESSAGE, DEFAULT_SV_DL_RATE, DEFAULT_SV_FPS,
    DEFAULT_SV_MAX_CLIENTS_PER_IP, DEFAULT_SV_MAX_RATE, DEFAULT_SV_TIMEOUT_SECS,
    DEFAULT_SV_ZOMBIETIME_SECS, MAX_ETGOLD_REQUIRED_MESSAGE_LEN, MapDescriptor, NATIVE_MAX_CLIENTS,
    NATIVE_MAX_GENTITIES, ServerConfig, check_mixed_map_rotation, validate_etgold_required_message,
};
pub use error::ServerError;
pub use fingerprint::{
    CLOCK_SKEW_BIN_US, CLOCK_SKEW_MAX_WINDOW_US, CLOCK_SKEW_MIN_WINDOW_US, ClockSkewEstimator,
    ClockSkewSignal, DEFAULT_MAX_FINGERPRINT_RECORDS, DEFAULT_RETENTION_DAYS, FingerprintAction,
    FingerprintMatcher, FingerprintStore, HandshakeSignal, IdentityHints, InputSignatureEstimator,
    InputSignatureSignal, MIN_CLOCK_SKEW_SAMPLES, MIN_INPUT_SIGNATURE_SAMPLES, MatchBreakdown,
    MatchConfidence, NetworkSignal, PRIVACY_DISCLOSURE_NOTICE, PlayerFingerprint, SECS_PER_DAY,
    SharedBanEntry, SubnetPrefix, hmac_sha256_hex,
};
pub use game_abi::{
    BinaryArch, BridgeGameHost, BuiltinClassicGameHost, COrientation, CPlane, CQTime, CTrace,
    ET_LEGACY_SERVER_VERSION_INT, GameEngineBridge, GameExport, GameHost, LocatedGameData,
    NativeGameHost, QagameBridgeTransport, SVF_BROADCAST, SVF_CLIENTMASK, SVF_NOCLIENT,
    SVF_NOTSINGLECLIENT, SVF_SINGLECLIENT, SnapshotEntityEntry, SyscallFn, etl_version,
    game_import, inspect_binary_arch, inspect_file_arch, qagame_library_candidates,
    qagame_library_name,
};
pub use interest::{
    AssembledSnapshotEntities, COARSE_SOUND_QUANT_STEP, ClientInterestState, DEFAULT_CELL_SIZE,
    DEFAULT_MTU_PAYLOAD_LIMIT, DEFAULT_MTU_TRAILER_RESERVE, DEFAULT_SNAPSHOT_MTU_BUDGET,
    DynamicMtuBudget, ENEMY_LOS_PADDING, EntityTeam, FAR_ENTITY_DISTANCE, InterestEngine,
    InterestResult, InterestWorkerPool, LOS_OPAQUE_MASK, NEAR_ENTITY_DISTANCE, ObserverChaseCamera,
    ObserverView, QuantizedSoundOrigin, SpatialGrid, TrackedEntity, evaluate_interest_parallel,
    evaluate_observer_interest, is_enemy_visible, measure_delta_entity_bits,
    quantize_out_of_sight_sound_origin, remaining_mtu_budget, route_sound_origin_for_observer,
    select_entities_for_observer, select_entities_with_dynamic_mtu,
};
pub use map_load_cache::{
    DiscoverableMapsCache, InfoBroadcastCoalescer, PreloadedMapPayload, format_discoverable_maps,
    load_map_payload_once,
};
pub use master::{
    MASTER_DNS_REFRESH_INTERVAL, MASTER_DNS_RETRY_INTERVAL, MASTER_HEARTBEAT_INTERVAL,
    MAX_MASTER_SERVERS, MAX_OOB_QUERY_TRACKED_IPS, MasterManager, MasterTargetSpec,
    OOB_QUERY_MAX_PER_WINDOW, OOB_QUERY_WINDOW, OobQueryLimiter, RCON_MAX_BACKOFF,
    RCON_MIN_INTERVAL, RconGuard, RconVerdict, parse_master_target_spec,
};
pub use punkbuster::{
    DefaultPunkBusterServerHost, DiscoveredPbBinary, MAX_PB_STAT_REPORTS, PbAuthDecision,
    PbLibraryDiscovery, PbStatReport, PunkBusterServerHost,
};
pub use pure::{
    ClientDownload, ClientDownloadState, DownloadRateLimiter, MAX_DOWNLOAD_BLOCK_SIZE,
    MAX_DOWNLOAD_FILE_BYTES, MAX_DOWNLOAD_WINDOW, MAX_UDP_DOWNLOAD_FILE_BYTES, PureManifest,
    PureVerifyResult, UDP_DOWNLOAD_RETRANSMIT_TIMEOUT, WwwdlAction,
};
pub use server::{
    DedicatedServer, MAX_DATAGRAMS_PER_FRAME, MAX_SNAPSHOT_ENTITIES, discover_qagame_library,
};
pub use territory::{
    CS_TERRITORY_CAPPOINTS_BASE, CS_TERRITORY_LINKS_BASE, CS_TERRITORY_META,
    CS_TERRITORY_REGIONS_BASE, CapturePointDef, CapturePointState, DEFAULT_CAPTURE_POINT_HEIGHT,
    DEFAULT_CAPTURE_POINT_RADIUS, ExpandedFireteamManager, ForwardSpawnState, GT_WOLF_CONQUEST,
    GT_WOLF_FRONTLINE, GT_WOLF_TERRITORY, MAX_NATIVE_FIRETEAM_SIZE, MAX_NATIVE_FIRETEAMS_PER_TEAM,
    MAX_TERRITORY_CAPPOINT_SLOTS, MAX_TERRITORY_CONFIGSTRING_BYTES, MAX_TERRITORY_LINK_SLOTS,
    MAX_TERRITORY_REGION_SLOTS, MatchOutcome, NATIVE_FIRETEAM_NAMES_ALLIES,
    NATIVE_FIRETEAM_NAMES_AXIS, NativeFireteam, PlayerPresence, REGION_FLAG_ATTACKABLE_ALLIES,
    REGION_FLAG_ATTACKABLE_AXIS, REGION_FLAG_CONTESTED, REGION_FLAG_CUT_OFF,
    REGION_FLAG_FORWARD_SPAWN, REGION_FLAG_HQ_ALLIES, REGION_FLAG_HQ_AXIS, REGION_FLAG_RALLY_POINT,
    RegionCaptureRule, RegionSpawnPoint, SpawnOption, SpawnOptionKind, SquadRallyPoint,
    TERRITORY_WIRE_VERSION, TerritoryConfig, TerritoryEngine, TerritoryError, TerritoryEvent,
    TerritoryMode, TerritoryRegionDef, TerritoryRegionState, TerritoryWireMeta, WinReason,
    parse_territory_meta_wire, team_from_wire,
};
pub use timing::{
    ClientTimingGuard, CommandTimingVerdict, MAX_ANTILAG_REWIND_MS, MAX_COMMANDS_PER_SECOND,
    MAX_SINGLE_CMD_MSEC, NATIVE_PMOVE_MSEC, NATIVE_SV_FPS, SPEEDHACK_DRIFT_LIMIT_MS,
    clamp_antilag_rewind_ms, native_pmove_config,
};
pub use vehicles::{
    NativeVehicleGameHost, PlayerSpawnDef, ServerVehicle, VEHICLE_ENTER_RADIUS,
    VEHICLE_ENTITY_BASE, VEHICLE_REPAIR_HP_PER_SEC, VEHICLE_REPAIR_RADIUS,
    VEHICLE_WEAPON_MAX_RANGE, VehicleAntilagSample, VehicleSoundEvent, VehicleSoundKind,
    VehicleSpawnDef, WP_PLIERS, parse_player_spawns, parse_vehicle_spawns,
};
pub use vote::{
    CS_VOTE_NO, CS_VOTE_STRING, CS_VOTE_TIME, CS_VOTE_YES, CallVoteManager, VOTE_DURATION_MS,
};
pub use world::{ServerWorld, tokenize_entity_string};
pub use world_bounds::{
    BoundsPlayerObservation, BoundsVehicleObservation, DEFAULT_RETURN_TIMEOUT_SECS,
    MAX_RETURN_TIMEOUT_SECS, MIN_RETURN_TIMEOUT_SECS, WORLDSPAWN_BOUNDS_MAXS_KEY,
    WORLDSPAWN_BOUNDS_MINS_KEY, WORLDSPAWN_BOUNDS_MODE_KEY, WORLDSPAWN_BOUNDS_RETURN_SECS_KEY,
    WorldBoundsEnforcementMode, WorldBoundsEvent, WorldBoundsPolicy, WorldBoundsTracker,
};
pub use xpsave::{
    DEFAULT_MAX_XPSAVE_RECORDS, DEFAULT_XPSAVE_EXPIRY_SECS, MAX_SKILL_XP, SavedPlayerXp,
    XPSAVE_STORE_FILENAME, XpSaveStore, normalize_xp_guid, sanitize_skill_xp, total_skill_xp,
};
