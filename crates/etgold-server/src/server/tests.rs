mod bot_parity;
mod classic_bots;
mod client_state;
mod connections;
mod console;
mod downloads;
mod map_loading;
mod native_bots;
mod snapshots;
mod territory;

use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use etgold_bsp::EgwManifest;
use etgold_cvar::{CvarFlags, InfoString};
use etgold_net::{
    CS_SYSTEMINFO, ClientEvent, ConnectionState, ETGOLD_CLIENT_VERSION, ETGOLD_USERINFO_KEY,
    EntityState, EtGoldCapabilities, EtGoldServerMode, MAX_PACKETLEN, NetClient, NetClientConfig,
    OobPacket, PlayerState, UdpTransport, UdpTransportConfig, UserCmd, build_connect_packet,
    build_getchallenge, build_getinfo, format_etgold_userinfo, parse_challenge_response,
    parse_info_response, parse_oob_packet,
};
use etgold_physics::{EgwCollisionWorld, IbspCollisionWorld, PERS_TEAM};
use glam::Vec3;

use super::*;
use crate::client::{ClientSlotState, ServerClient};
use crate::config::{DEFAULT_ETGOLD_REQUIRED_MESSAGE, MapDescriptor, ServerConfig};
use crate::error::ServerError;
use crate::game_abi::{
    BuiltinClassicGameHost, GameEngineBridge, GameHost, HostCombatEvent, SnapshotEntityEntry,
};
use crate::interest::{EntityTeam, TrackedEntity};
use crate::vehicles::{NativeVehicleGameHost, VehicleSoundEvent};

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
    fn console_command(&mut self, engine: &mut dyn GameEngineBridge) -> Result<bool, ServerError> {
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
    fn console_command(&mut self, _engine: &mut dyn GameEngineBridge) -> Result<bool, ServerError> {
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

fn empty_world(name: &str, world_mins: [f32; 3], world_maxs: [f32; 3]) -> EgwManifest {
    EgwManifest {
        version: etgold_bsp::EGW_FORMAT_VERSION,
        name: name.to_owned(),
        world_mins,
        world_maxs,
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: String::new(),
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
    }
}
