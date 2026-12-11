//! Protocol 84 & ET:Legacy UDP networking: OOB queries/handshake, Netchan fragmentation & XOR
//! scrambling, id Tech 3 adaptive Huffman bitstream, delta-compressed snapshots, `svc_download`,
//! and `clc_move` / `usercmd_t` streaming.
//!
//! This crate is 100% pure Rust (Bevy-free) and targets wire-level compatibility with
//! Wolfenstein: Enemy Territory 2.60b (`etmain`) and ET:Legacy (`etlded`, `legacy`).

pub mod address;
pub mod agent;
pub mod auth;
pub mod bot_debug;
pub mod browser;
pub mod bytedirs;
pub mod client;
pub mod clock;
pub mod cvars;
pub mod demo;
pub mod demo_reader;
mod entropy;
pub mod error;
pub mod etkey;
pub mod far_noise;
pub mod huffman;
pub mod md5;
pub mod msg;
pub mod netchan;
pub mod netsim;
pub mod oob;
pub mod pacing;
pub mod protocol;
pub mod server_cmd;
pub mod server_msg;
pub mod snapshot;
#[cfg(any(test, feature = "load-test-swarm"))]
pub mod swarm;
pub mod systeminfo;
pub mod territory;
pub mod transport;
pub mod vehicle;
pub mod vehicle_defs;

pub use address::{AddressFamily, PORT_SERVER, ServerTarget, resolve_server_address};
pub use agent::{PRODUCT_LABEL, UserAgent};
pub use auth::{
    AUTH_DEFAULT_SERVER, AUTH_TOKEN_FILE, AuthAction, AuthHttp, AuthState, clear_token,
    login_command, login_response_command, read_token, write_token,
};
pub use browser::{
    BrowserConfig, BrowserEvent, BrowserServer, BrowserService, Datagram, MASTER_SERVER_NAME,
    PORT_MASTER, PingState, ServerBrowser, ServerSource, register_browser_cvars, resolve_master,
};
pub use bytedirs::{BYTEDIRS, byte_to_dir, dir_to_byte};
pub use client::{
    ClientEvent, ConnectionState, DEFAULT_ACTIVE_TIMEOUT, DEFAULT_RETRANSMIT_INTERVAL,
    DEFAULT_TIMEOUT, INTERRUPTED_CMD_LAG_MS, INTERRUPTED_PROBE_INTERVAL,
    INTERRUPTED_SILENCE_THRESHOLD, InterruptionDiagnostics, NetClient, NetClientConfig,
    SnapshotStats, TIMEOUT_MESSAGE,
};
pub use clock::{
    ClockError, ClockFrame, MASK_CGAMEFLAGS_SERVERTIMEDELTA,
    MASK_CGAMEFLAGS_SERVERTIMEDELTA_BACKWARD, MASK_CGAMEFLAGS_SERVERTIMEDELTA_FORWARD,
    MASK_CGAMEFLAGS_SHOWGAMEVIEW, SNAPFLAG_NOT_ACTIVE, SNAPFLAG_RATE_DELAYED, SNAPFLAG_SERVERCOUNT,
    ServerClock, ServerClockConfig, TimeDeltaAdjustment,
};
pub use cvars::{random_qport, register_net_cvars};
pub use demo::{
    AA_DEMORECORD, DEMO_DIR, DemoStatus, DemoWriter, autorecord_name, cl_autorecord_name,
    demo_extension, demo_relative_path, list_demos, next_free_demo_name, numbered_demo_name,
    read_demo_messages,
};
pub use demo_reader::{
    DEFAULT_MAX_REWIND_BACKUPS, DemoInfo, DemoReader, MAX_REWIND_BACKUPS, MIN_KEYFRAME_INTERVAL_MS,
    REWIND_LEAD_MS, SeekPlan, plan_seek,
};
pub use error::NetError;
pub use etkey::{
    ETKEY_FILE, ETKEY_SIZE, ETPRO_GUID_CVAR, MOD_GUID_CVARS, N_GUID_CVAR, NITMOD_DAT_FILE,
    SIL_GUID_CVAR, SILENT_DAT_FILE, derive_etpro_guid, ensure_cl_guid, etkey_path, guid_from_etkey,
    guid_from_mod_secret, import_etkey, load_guid, load_or_generate_nitmod_guid,
    load_or_generate_silent_guid, nitmod_dat_path, register_cl_guid, register_mod_guid,
    silent_dat_path, sync_mod_guid_cvars, userinfo_from_cvars,
};
pub use huffman::{
    HMAX, HuffTree, INTERNAL_NODE, MAX_HUFF_NODES, MSG_HDATA, NYT, StaticHuffCodec,
    compress_at_offset, compress_slice, decompress_at_offset, decompress_slice, get_bit,
    msg_huffman, msg_huffman_codec, put_bit,
};
pub use msg::{
    BIG_INFO_STRING, MAX_MSGLEN, MAX_STRING_CHARS, MsgReader, MsgWriter, angle2short, msg_hash_key,
    short2angle, truncate_reliable_command,
};
pub use netchan::{
    CL_DECODE_START, CL_ENCODE_START, FRAGMENT_BIT, FRAGMENT_SIZE, FRGMNT_BIT, MAX_PACKETLEN,
    NetSource, Netchan, NetchanHeader, NetchanPacket, netchan_decode, netchan_decode_from_header,
    netchan_encode, netchan_encode_from_header,
};
pub use netsim::PacketSimulator;
pub use oob::{
    CONNECT_HUFFMAN_OFFSET, ChallengeResponse, ETGOLD_MIN_KEY, ETGOLD_MODE_KEY, EtGoldServerMode,
    MAX_PB_PAYLOAD_LEN, OOB_HEADER, OobPacket, PB_OOB_PREFIX, PROTOCOL_MISMATCH_ERROR_LONG,
    PunkBusterPacket, ServerInfo, ServerListKind, ServerListResponse, ServerPrint, ServerStatus,
    StatusPlayer, build_connect_packet, build_get_blocked_servers, build_getchallenge,
    build_getinfo, build_getservers_84, build_getservers_ext_query, build_getservers_query,
    build_getstatus, build_info_response, build_oob_print, build_pb_oob_packet, build_rcon,
    build_status_response, is_oob_packet, parse_challenge_response, parse_connect_packet,
    parse_connect_response, parse_disconnect, parse_etgold_server_info, parse_getservers_response,
    parse_info_response, parse_oob_packet, parse_pb_oob_packet, parse_punkbuster_flag,
    parse_server_list, parse_status_response, set_etgold_server_info,
};
pub use pacing::{
    DEFAULT_MAX_PACKETS, MAX_MAX_PACKETS, MAX_USERCMDS_PER_FRAME, MIN_MAX_PACKETS, NewUserCmd,
    PRE_GAMESTATE_PACKET_INTERVAL_MS, UserCmdPacing, create_new_usercmd,
    create_new_usercmds_with_interval, is_lan_address, ready_to_send_packet, send_packet_if_ready,
};
pub use protocol::{
    ANIM_BITS, CABINET_INFINITE_STOCK, CLASSIC_MAX_CLIENTS, CMD_BACKUP, CMD_MASK, CS_PLAYERS,
    CS_PLAYERS_EXT, ClcOp, ClientBitset, ENTITY_STATE_FIELDS, ENTITYNUM_NONE, EntityState,
    FLOAT_INT_BIAS, FLOAT_INT_BITS, GENTITYNUM_BITS, MAX_CLIENT_BITSET_BYTES, MAX_CONFIGSTRINGS,
    MAX_GENTITIES, MAX_HOLDABLE, MAX_MAP_AREA_BYTES, MAX_PACKET_USERCMDS, MAX_PERSISTANT,
    MAX_POWERUPS, MAX_PS_EVENTS, MAX_RELIABLE_COMMANDS, MAX_STATS, MAX_WEAPONS,
    NATIVE_CABINET_STATIC_STAND_DENSITY, NATIVE_ENTITY_STATE_FIELDS, NATIVE_ENTITYNUM_NONE,
    NATIVE_GENTITYNUM_BITS, NATIVE_MAX_CLIENTS, NATIVE_MAX_GENTITIES, NATIVE_PLAYER_STATE_FIELDS,
    NetFieldSpec, PACKET_BACKUP, PACKET_MASK, PLAYER_STATE_FIELDS, POSITION_COARSE_STEP,
    POSITION_FULL_DISTANCE_SQ, POSITION_MEDIUM_DISTANCE_SQ, POSITION_MEDIUM_STEP, PROTOCOL_VERSION,
    PlayerState, PositionPrecision, ProtocolProfile, SvcOp, Trajectory, TrajectoryType, UserCmd,
    buttons, delta_entity_bit_len, player_configstring_index, quantize_position, read_delta_entity,
    read_delta_playerstate, read_delta_usercmd_key, select_position_precision, write_delta_entity,
    write_delta_playerstate, write_delta_usercmd_key,
};
pub use server_cmd::{
    ERR_BCS_OVERFLOW, ERR_CS_RANGE, ERR_RELIABLE_CYCLED_OUT, ServerCommandAction,
    ServerCommandFilter,
};
pub use server_msg::{
    ClientMessage, DEFAULT_MASTER_HEARTBEAT, FLATLINE_HEARTBEAT,
    MAX_CLIENT_RELIABLE_COMMANDS_PER_PACKET, ServerOobRequest, build_challenge_response,
    build_connect_response, build_master_heartbeat, build_oob_error_dialog, build_oob_print_reply,
    build_server_message, build_server_message_into, encode_server_message, parse_client_message,
    parse_client_message_into, parse_server_oob_packet, write_download_error,
    write_download_www_redirect, write_server_command,
};
pub use snapshot::{
    DL_FLAG_DISCON, DL_FLAG_URL, DLTYPE_WWW, DownloadBlock, DownloadMessage, Gamestate,
    InlineAreaMask, ServerEvent, ServerMessage, Snapshot, SnapshotHistory, parse_download,
    parse_gamestate, parse_packet_entities, parse_server_message, write_download_block,
    write_gamestate, write_snapshot, write_snapshot_with_slice,
};
#[cfg(any(test, feature = "load-test-swarm"))]
pub use swarm::{
    DEFAULT_ACTIVATE_PULSE_TICKS, DEFAULT_SWARM_TICK_MS, LoadTestSwarm, MAX_SWARM_CLIENTS,
    SwarmBehavior, SwarmClient, SwarmConfig, SwarmStats, SwarmVehicleConfig, SwarmVehicleContext,
    SwarmVehicleRole, VEHICLE_TYPE_TANK, VEHICLE_TYPE_TRANSPORT_TRUCK, generate_scripted_usercmd,
    generate_vehicle_usercmd,
};
pub use systeminfo::{
    CS_SVCVAR, CS_SYSTEMINFO, ET_VERSION, ETGOLD_CLIENT_VERSION, ETGOLD_PROFILE_KEY,
    ETGOLD_USERINFO_KEY, EtGoldCapabilities, EtGoldUserInfo, MAX_ETGOLD_USERINFO_LEN,
    MAX_SEMVER_LEN, MAX_SERVER_FOG_DIST, MAX_SERVER_VIEW_DIST, MAX_SV_ETGOLD_MAPS_LEN,
    MIN_SERVER_FOG_DIST, MIN_SERVER_VIEW_DIST, SV_ETGOLD_MAPS_KEY, SV_FOG_DIST_KEY,
    SV_MIN_VIEW_DIST_KEY, SemVer, ServerViewLimits, SystemInfoChange, apply_system_info,
    client_etgold_userinfo, client_uinfo, current_client_semver, format_etgold_userinfo,
    format_systeminfo_maps, invalid_game_dir, is_client_compatible, parse_etgold_userinfo,
    parse_semver, parse_systeminfo_maps, parse_systeminfo_profile, parse_systeminfo_view_limits,
    parse_userinfo_etgold, satisfies_etgold_min, sync_userinfo_cvars,
};
pub use territory::{
    CS_TERRITORY_CAPPOINTS_BASE, CS_TERRITORY_END, CS_TERRITORY_LINKS_BASE, CS_TERRITORY_META,
    CS_TERRITORY_REGIONS_BASE, GT_WOLF_CONQUEST, GT_WOLF_FRONTLINE, GT_WOLF_TERRITORY,
    MAX_NATIVE_FIRETEAM_SIZE, MAX_NATIVE_FIRETEAMS_PER_TEAM, MAX_TERRITORY_CAPPOINT_SLOTS,
    MAX_TERRITORY_CONFIGSTRING_BYTES, MAX_TERRITORY_LINK_SLOTS, MAX_TERRITORY_REGION_SLOTS,
    NATIVE_FIRETEAM_NAMES_ALLIES, NATIVE_FIRETEAM_NAMES_AXIS, REGION_FLAG_ATTACKABLE_ALLIES,
    REGION_FLAG_ATTACKABLE_AXIS, REGION_FLAG_CONTESTED, REGION_FLAG_CUT_OFF,
    REGION_FLAG_FORWARD_SPAWN, REGION_FLAG_HQ_ALLIES, REGION_FLAG_HQ_AXIS, REGION_FLAG_RALLY_POINT,
    TERRITORY_FORWARD_SPAWN_ID_BASE, TERRITORY_RALLY_SPAWN_ID_BASE, TERRITORY_WIRE_VERSION,
    TerritoryMode, is_territory_configstring,
};
pub use transport::{
    DEFAULT_RECV_BUFFER_SIZE, DEFAULT_SEND_BUFFER_SIZE, MAX_BATCH_SIZE, SERVER_RECV_BUFFER_SIZE,
    SERVER_SEND_BUFFER_SIZE, UdpTransport, UdpTransportConfig,
};
pub use vehicle::{
    EF_VEHICLE_SEATED, ET_VEHICLE, NATIVE_ORIENTED_BOX_DENSITY, PlayerVehicleSeat,
    SEAT_EMPTY_OCCUPANT, VEHICLE_FLAG_CANNON_FIRING, VEHICLE_FLAG_DESTROYED,
    VEHICLE_FLAG_MG_FIRING, VEHICLE_FLAG_MG_OVERHEATED, VIEWLOCK_VEHICLE_BASE, VehicleNetState,
    WIRE_MAX_VEHICLE_SEATS, decode_entity_vehicle_seat, decode_player_vehicle_seat,
    encode_entity_vehicle_seat, encode_player_vehicle_seat,
};
pub use vehicle_defs::{
    CS_VEHICLE_DEFS_BASE, CS_VEHICLE_DEFS_END, MAX_VEHICLE_DEF_CONFIGSTRING_BYTES,
    MAX_VEHICLE_DEF_CS_SLOTS, MAX_WIRE_VEHICLE_DEFS, VEHICLE_DEF_WIRE_PREFIX, VehicleDefWireEntry,
    VehicleDefWireError, WIRE_VEHICLE_DEF_TANK, WIRE_VEHICLE_DEF_TRANSPORT_TRUCK,
    decode_entity_vehicle_def_id, decode_vehicle_def_configstrings, encode_entity_vehicle_def_id,
    encode_vehicle_def_configstrings, is_vehicle_def_configstring, parse_vehicle_def_configstring,
    vehicle_def_id_from_modelindex, vehicle_def_id_from_wire_u8, vehicle_def_id_to_modelindex,
    vehicle_def_id_to_wire_u8,
};
