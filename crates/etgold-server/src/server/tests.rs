mod anticheat_and_pb;
mod bot_parity;
mod bots;
mod classic_bots;
mod commands;
mod downloads;
mod handshake;
mod map_change;
mod snapshots;
mod territory;

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::time::{Duration, Instant};

use etgold_bsp::{EgwManifest, EgwNavMesh};
use etgold_cvar::{CvarFlags, InfoString};
use etgold_net::{
    CS_SYSTEMINFO, ClientEvent, ConnectionState, ETGOLD_CLIENT_VERSION, ETGOLD_PROFILE_KEY,
    ETGOLD_USERINFO_KEY, EntityState, EtGoldCapabilities, EtGoldServerMode, MAX_PACKETLEN,
    MAX_RELIABLE_COMMANDS, NetClient, NetClientConfig, OobPacket, PlayerState, ProtocolProfile,
    SNAPFLAG_NOT_ACTIVE, SV_ETGOLD_MAPS_KEY, ServerPrint, UdpTransport, UdpTransportConfig,
    UserCmd, build_connect_packet, build_getchallenge, build_getinfo, build_getstatus,
    build_oob_print_reply, build_rcon, format_etgold_userinfo, parse_challenge_response,
    parse_info_response, parse_oob_packet, parse_status_response,
};
use etgold_physics::{EgwCollisionWorld, IbspCollisionWorld, PERS_TEAM, PmType, STAT_HEALTH};
use glam::Vec3;

use super::engine_bridge::ServerState;
use super::io_helpers::{chunk_rcon_output, current_unix_epoch_secs, server_version_string};
use super::*;
use crate::challenge::CHALLENGE_MIN_INTERVAL;
use crate::client::{ClientSlotState, ServerClient};
use crate::config::{
    CLASSIC_MAX_GENTITIES, DEFAULT_ETGOLD_REQUIRED_MESSAGE, MapDescriptor, ServerConfig,
};
use crate::error::ServerError;
use crate::fingerprint::{FingerprintStore, PRIVACY_DISCLOSURE_NOTICE};
use crate::game_abi::{
    BuiltinClassicGameHost, GameEngineBridge, GameHost, HostCombatEvent, SVF_BROADCAST,
    SVF_CLIENTMASK, SVF_NOCLIENT, SVF_NOTSINGLECLIENT, SVF_SINGLECLIENT, SnapshotEntityEntry,
    qagame_library_candidates,
};
use crate::interest::{EntityTeam, TrackedEntity};
use crate::pure::{MAX_DOWNLOAD_WINDOW, PureManifest};
use crate::territory::{
    GT_WOLF_TERRITORY, MatchOutcome, NATIVE_FIRETEAM_NAMES_AXIS, TerritoryHostEvent, TerritoryMode,
    WinReason,
};
use crate::timing::CommandTimingVerdict;
use crate::vehicles::{NativeVehicleGameHost, VehicleSoundEvent, VehicleSoundKind};
use crate::xpsave::{DEFAULT_XPSAVE_EXPIRY_SECS, XpSaveStore};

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

fn build_test_pcm_wav(sample_rate: u32, channels: u16, bits: u16, data_bytes: usize) -> Vec<u8> {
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
    let mut client = ServerClient::new_connected(slot, addr, port, 1000 + slot as i32, uinfo, now);
    client.update_profile_for_mode(EtGoldServerMode::Native);
    client.state = ClientSlotState::Active;
    client.pure_verified = true;
    client
}

fn connect_native_client_with_guid(
    server: &mut DedicatedServer,
    name: &str,
    guid: &str,
    now: &mut Instant,
) -> (NetClient, i32) {
    let mut client_cfg = NetClientConfig::default();
    client_cfg.userinfo.set("name", name).unwrap();
    client_cfg.userinfo.set("cl_guid", guid).unwrap();
    client_cfg
        .userinfo
        .set(ETGOLD_USERINFO_KEY, &native_etgold_userinfo())
        .unwrap();
    let mut client = NetClient::bind_ephemeral(client_cfg).expect("bind client");
    client.connect(server.local_addr()).expect("connect");

    let mut got_snapshot = false;
    let mut active = false;
    for step in 0i32..40 {
        *now += Duration::from_millis(50);
        server.tick(50, *now).expect("server tick");
        for ev in client.poll().expect("client poll") {
            if let ClientEvent::Snapshot(snap) = ev
                && snap.valid
            {
                got_snapshot = true;
            }
        }
        let server_active = usize::try_from(client.client_num())
            .ok()
            .and_then(|s| server.state.clients.get(s))
            .and_then(Option::as_ref)
            .is_some_and(|c| c.state == ClientSlotState::Active);
        if got_snapshot && server_active {
            active = true;
            break;
        }
        if client.state() >= ConnectionState::Primed {
            let cmd = UserCmd {
                server_time: server.state.level_time_ms.saturating_add((step + 1) * 50),
                ..Default::default()
            };
            client.push_usercmd(cmd);
            let _ = client.send_packet(false);
        }
    }
    assert!(active, "native client '{name}' should reach Active state");
    let slot = client.client_num();
    (client, slot)
}

use snapshots::{MockNativeInterestHost, MockVisibilityHost};
