//! Client-side `etmain` / ET:Legacy game logic, prediction reconciliation, entity trajectory
//! interpolation, weapons, entity event dispatch, all 5 W:ET classes, and map objectives.
//!
//! This crate is 100% pure Rust (Bevy-free) and exposes the ADR #2 [`ClientEngineApi`] /
//! [`CGameModule`] boundary so engine integration stays cleanly decoupled from game rules.

pub mod bg_public;
pub mod classes;
pub mod compat;
pub mod engine_api;
pub mod etgfx;
pub mod events;
pub mod game_assets;
pub mod interp;
pub mod items;
pub mod lightstyles;
pub mod locations;
pub mod multiview;
pub mod native_bridge;
pub mod objectives;
pub mod predict;
pub mod profile;
pub mod scene_entities;
pub mod scene_plan;
pub mod shoutcast;
pub mod skill_rating;
pub mod splines;
pub mod state;
pub mod tank_audio;
pub mod territory;
pub mod vehicles;
pub mod view;
pub mod weapons;

pub use bg_public::{EF_TAGCONNECT, EF_TELEPORT_BIT, ET_GAMEMANAGER, ET_VEHICLE};
pub use classes::{
    ClassChargeConfig, NUM_RANKS, PlayerClass, RANK_XP_THRESHOLDS, SK_NUM_SKILLS, SKILL_NAMES,
    SKILL_XP_THRESHOLDS, SkillCategory, Team, adrenaline_fov_boost_deg, calculate_charge_fraction,
    class_recharge_time_ms, cursor_hints, primary_weapons_for, rank_for_xp, rank_title,
    sidearm_for, skill_level_for_xp,
};
pub use compat::{CompatLog, PredictionMissStats};
pub use engine_api::{
    CGAME_CVARS, CGameAudioEvent, CGameChatMessage, CGameCvarDef, CGameDecalEvent, CGameError,
    CGameFrameInput, CGameGibEvent, CGameHitEvent, CGameHudAlert, CGameKillFeedEntry,
    CGameLightEvent, CGameModule, CGameOutput, CGamePrompt, CGameRenderEvent, CGameShaderRemap,
    CGameShotEvent, CGameVfxEvent, CGameVoiceChat, CGameXpGain, CHAN_ANNOUNCER, CHAN_AUTO,
    CHAN_BODY, CHAN_ITEM, CHAN_LOCAL, CHAN_LOCAL_SOUND, CHAN_VOICE, CHAN_WEAPON, ClientEngineApi,
    DecalKind, HitEventKind, HudAlertChannel, PopupIcon, RecordingEngineApi, SND_CUTOFF,
    SND_CUTOFF_ALL, SND_NO_ATTENUATION, SND_NOCUT, SND_OKTOCUT, SND_PAUSABLE, SND_REQUESTCUT,
    SOUND_RANGE_DEFAULT, ScriptSpeakerAction, ShotHand, VfxKind, VoiceChatMode,
};
pub use events::{
    EV_EVENT_BITS, EV_EVENT_MASK, EntityEvent, EventContext, EventDispatcher, MeansOfDeath,
    PlayerEventRecord, decode_byte_dir,
};
pub use game_assets::{BuiltinAssets, GameAssetIndex};
pub use interp::{
    DEFAULT_GRAVITY, InterpolatedEntity, MAX_BUFFERED_SNAPSHOTS, SOLID_BMODEL,
    SnapshotInterpolator, angles_to_axis, attach_to_tag, axis_to_angles, beam_endpoints_at,
    bg_evaluate_trajectory, bg_evaluate_trajectory_delta,
    bg_evaluate_trajectory_delta_with_gravity, bg_evaluate_trajectory_ex,
    bg_evaluate_trajectory_with_gravity, decode_packed_solid_bounds, encode_packed_solid_bounds,
    entity_angles_at, entity_origin_at, interpolate_player_state, is_snapshot_teleport, lerp_angle,
    lerp_angles, normalize_angle_360, server_count_changed, shortest_angle_delta,
};
pub use items::{
    BG_ITEMLIST, ITEM_MAX_ITEMS, ItemDef, ItemType, item_by_classname, item_by_index,
    item_by_index_for, item_by_index_for_profile,
};
pub use locations::{
    DEFAULT_LOCATIONS_MODE, LOC_FTEAM, LOC_KEEPUNKNOWN, LOC_LANDMINES, LOC_SHOWCOORDS,
    LOC_SHOWDISTANCE, LOC_TCHAT, LOC_VCHAT, LocationGrid, MapCoords, MapLocation, MapLocations,
    parse_location_file,
};
pub use multiview::{CastInfo, MultiviewState, MvClientInfo, MvWindowLayout, mv_client_list};
pub use native_bridge::{
    BRIDGE_IPC_VERSION, BinaryArch, BridgeCGameModule, BridgeEngineCallback, BridgeError,
    BridgeIpcRequest, BridgeIpcResponse, BridgeTransport, MAX_BRIDGE_IPC_FRAME_BYTES,
    MAX_ENGINE_CALLBACKS_PER_CALL, NativeBridgeTrustPolicy, TrustDecision, decode_ipc_frame,
    encode_ipc_frame, inspect_binary_arch,
};
pub use objectives::{
    ActiveVote, CS_CONFIGNAME, CS_CUSTOM_START, CS_ETJUMP_WS_KEYS, CS_ETPRO_CLASSLIMITS,
    CS_ETPRO_FORCECVAR, CS_FIRETEAMS, CS_GAME_VERSION, CS_INTERMISSION, CS_LEVEL_START_TIME,
    CS_MAIN_ALLIES_OBJECTIVE, CS_MAIN_AXIS_OBJECTIVE, CS_MESSAGE, CS_MODELS, CS_MOTD,
    CS_MULTI_INFO, CS_MULTI_MAPWINNER, CS_MULTI_OBJECTIVE, CS_MULTI_SPAWNTARGETS, CS_MUSIC,
    CS_OID_DATA, CS_OID_TRIGGERS, CS_PLAYERS, CS_PLAYERS_EXT, CS_SERVERINFO, CS_SHADERS,
    CS_SHADERSTATE, CS_SOUNDS, CS_SYSTEMINFO, CS_TEAMRESTRICTIONS, CS_UPGRADERANGE, CS_VERSIONINFO,
    CS_VOTE_NO, CS_VOTE_STRING, CS_VOTE_TIME, CS_VOTE_YES, CS_WARMUP, CS_WOLFINFO,
    ConfigstringDecoder, DecodedConfigstring, FIRETEAM_NAMES_ALLIES, FIRETEAM_NAMES_AXIS,
    FireteamInfo, GT_WOLF_LMS, GameStateKind, MAX_CLIENTS, MAX_CLIENTS_NATIVE, MAX_CUSTOM_CS,
    MAX_MODELS, MAX_MULTI_SPAWNTARGETS, MAX_OID_TRIGGERS, MAX_SOUNDS, MapEntityInfo, MatchInfo,
    ObjectiveMarker, ObjectiveState, PlayerInfo, ScoreEntry, SkillLevelTable, SpawnPointInfo,
    TeamInfoEntry, TeamLandmineSupply, TeamRestrictions, VOTE_DURATION_MS, extract_int,
    map_entity_type, parse_jaymod_map_entities, parse_map_entities, parse_shader_state,
    parse_upgrade_range,
};
pub use predict::{
    DEFAULT_ERROR_DECAY_MS, MAX_PREDICT_ERROR_UNITS, MIN_PREDICT_ERROR_UNITS, PredictionState,
    apply_pmove_to_player_state, net_pm_type_to_physics, physics_pm_type_to_net,
    player_state_to_pmove, pmove_input_to_usercmd, usercmd_to_pmove_input,
};
pub use profile::{GameDialect, GameProfile, WireLayout, event_profile, normalize_snapshot};
pub use scene_entities::{
    BuiltinSceneEffect, MAX_DLIGHT_INTENSITY, MAX_DLIGHT_RADIUS, MAX_EFFECT_RADIUS,
    MAX_EFFECT_SCALE, MAX_ENTITY_PATH_LEN, MAX_MODEL_SCALE, MAX_SCENE_DLIGHTS, MAX_SCENE_EFFECTS,
    MAX_SCENE_EFFECTS_PER_SEC, MAX_SCENE_ENTITIES, MAX_SCENE_MODELS, MAX_SCENE_PLAYERS,
    MAX_WEATHER_INTENSITY, MIN_DLIGHT_INTENSITY, MIN_DLIGHT_RADIUS, MIN_EFFECT_RADIUS,
    MIN_EFFECT_SCALE, MIN_MODEL_SCALE, SYNTHETIC_DLIGHT_BASE_ENTITY, SYNTHETIC_EFFECT_BASE_ENTITY,
    SYNTHETIC_MODEL_BASE_ENTITY, SYNTHETIC_PLAYER_BASE_ENTITY, SceneAnimRef, SceneDlightEntity,
    SceneEffectEntity, SceneEntity, SceneModelEntity, ScenePlayerEntity, SceneWeather,
    SceneWeatherKind, SyntheticModelRecord, SyntheticPlayerRecord, SyntheticSceneBundle,
    SyntheticTimedEffect, build_continuous_effect_entity, build_synthetic_fire_shot,
    build_synthetic_scene, default_weapon_for, emit_builtin_scene_effect, parse_scene_class,
    parse_scene_team, parse_scene_weapon, resolve_character_anim, resolve_character_anim_tables,
    stock_character_path,
};
pub use scene_plan::{
    MAX_FIXED_STEP_MS, MAX_SCENE_TIME_MS, MIN_FIXED_STEP_MS, SCENE_SHOT_LOOK_DISTANCE,
    SceneAvalancheState, SceneBrushOverride, SceneCvarValue, SceneEventState, SceneFogState,
    SceneManifest, SceneManifestEntry, ScenePickupState, ScenePlan, ScenePlanError, ScenePreset,
    SceneRenderItem, SceneScenarioTeam, SceneSettle, SceneShot, SceneSpanState, SceneTime,
    SceneTimeMode, SceneTrainPosition, angles_to_look_et, format_scene_shot_toml,
    is_valid_scene_ident, vertical_fov_rad_to_et_fov_deg,
};
pub use skill_rating::{SkillRatingState, map_bias_percent, parse_imsr_pairs};
pub use splines::{SplinePath, SplinePaths};
pub use state::{
    CGameRuntime, CGameState, HQ_MESSAGES, LimboState, MAX_KILL_FEED_ENTRIES, MapVoteCandidate,
    MapVoteState, ModServerFlags, PendingComplaint, PortalCameraState, UserCmdValue,
    VehicleDefLoadReport, unescape_unicode,
};
pub use territory::{
    ActiveCaptureZoneHud, CS_TERRITORY_CAPPOINTS_BASE, CS_TERRITORY_END, CS_TERRITORY_LINKS_BASE,
    CS_TERRITORY_META, CS_TERRITORY_REGIONS_BASE, CapturePointView, GT_WOLF_CONQUEST,
    GT_WOLF_FRONTLINE, GT_WOLF_TERRITORY, MAX_TERRITORY_CAPPOINT_SLOTS, MAX_TERRITORY_LINK_SLOTS,
    MAX_TERRITORY_REGION_SLOTS, REGION_EXT_FLAG_INACTIVE, REGION_FLAG_ATTACKABLE_ALLIES,
    REGION_FLAG_ATTACKABLE_AXIS, REGION_FLAG_CONTESTED, REGION_FLAG_CUT_OFF,
    REGION_FLAG_FORWARD_SPAWN, REGION_FLAG_HQ_ALLIES, REGION_FLAG_HQ_AXIS, REGION_FLAG_RALLY_POINT,
    TERRITORY_WIRE_VERSION, TerritoryAnnouncement, TerritoryAnnouncementKind, TerritoryHudState,
    TerritoryLinkView, TerritoryMapOverlay, TerritoryPreset, TerritoryRegionView,
    is_territory_configstring,
};
pub use vehicles::{
    ClientVehiclePredictor, LocalSeatedVehicle, VehicleCameraMode, VehicleCameraPose,
    VehicleHudSeat, VehicleHudState, build_vehicle_hud, build_vehicle_hud_with_registry,
    builtin_vehicle_registry, compute_vehicle_camera, compute_vehicle_camera_with_spec,
    decode_vehicle_def_id, fallback_vehicle_type_for_spec, interpolated_vehicle_move_with_registry,
    local_vehicle_view, net_state_to_vehicle_move, net_state_to_vehicle_move_with_registry,
    net_state_to_vehicle_move_with_spec, resolve_seated_entity_pose,
    resolve_seated_entity_pose_with_registry, seated_crew_pose, seated_crew_pose_with_registry,
    suspension_tuning_for_spec,
};
pub use view::{
    DUCK_TIME, PRONE_TIME, ViewHeightEvent, ViewInput, ViewOutput, ViewSettings, ViewState,
    hor_plus_fov,
};
pub use weapons::{
    MAX_WEAP_BANKS_MP, MAX_WEAPS_IN_BANK_MP, ModWeaponMeta, SoundSurface, ViewModelState,
    W_MAX_SND_SURF, WEAPON_BANKS_MP, WeaponAnimState, WeaponCategory, WeaponDef, WeaponId,
    WeaponSelectConfig, WeaponSelectContext, WeaponSelection, mod_weapon_metadata_for,
    mortar_crouch_eye_in_water, weapon_bank_index, weapon_def, weapon_equiv,
    weapon_id_or_mod_fallback_for, weapon_selectable, zoom_limits,
};
