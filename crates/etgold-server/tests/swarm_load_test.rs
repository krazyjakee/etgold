//! Loopback UDP integration tests for `EtGoldNative` 128-client swarm scaling (#51) and
//! multi-crew vehicle combat (#58) against [`DedicatedServer`].

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use etgold_bsp::{
    EGW_FORMAT_VERSION, EgwBrushPlane, EgwCollisionBrush, EgwHeightfieldTile,
    EgwHeightfieldTileData, EgwManifest, EgwSunLight,
};
use etgold_cvar::InfoString;
use etgold_net::{
    CLASSIC_MAX_CLIENTS, CS_PLAYERS, CS_PLAYERS_EXT, ClcOp, ET_VEHICLE, ETGOLD_CLIENT_VERSION,
    ETGOLD_USERINFO_KEY, EtGoldCapabilities, MAX_MSGLEN, MAX_PACKETLEN, MAX_RELIABLE_COMMANDS,
    MsgReader, MsgWriter, NATIVE_MAX_CLIENTS, Netchan, OobPacket, PROTOCOL_VERSION,
    PlayerVehicleSeat, ProtocolProfile, ServerEvent, Snapshot, SnapshotHistory, UdpTransport,
    UdpTransportConfig, UserCmd, VehicleNetState, angle2short, build_connect_packet,
    build_getchallenge, buttons, decode_player_vehicle_seat, format_etgold_userinfo, msg_hash_key,
    netchan_decode_from_header, netchan_encode_from_header, parse_challenge_response,
    parse_oob_packet, parse_server_message, player_configstring_index, write_delta_usercmd_key,
};
use etgold_physics::CONTENTS_SOLID;
use etgold_server::{DedicatedServer, ServerConfig};

struct LoopbackClient {
    index: usize,
    socket: UdpTransport,
    server_addr: SocketAddr,
    qport: u16,
    challenge: i32,
    connected_oob: bool,
    netchan: Option<Netchan>,
    history: SnapshotHistory,
    server_id: i32,
    client_num: i32,
    checksum_feed: i32,
    server_message_sequence: i32,
    server_command_sequence: i32,
    server_commands: Vec<Vec<u8>>,
    reliable_sequence: i32,
    reliable_acknowledge: i32,
    reliable_commands: Vec<String>,
    configstrings: BTreeMap<u16, String>,
    gamestate_received: bool,
    protocol_profile: Option<ProtocolProfile>,
    snapshots: Vec<Snapshot>,
    max_rx_datagram_bytes: usize,
    rx_payload: Vec<u8>,
}

impl LoopbackClient {
    fn bind(index: usize, server_addr: SocketAddr) -> Self {
        let socket = UdpTransport::bind(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
            UdpTransportConfig::default(),
        )
        .expect("bind loopback client UDP socket");
        Self {
            index,
            socket,
            server_addr,
            qport: 12_000_u16.wrapping_add(index as u16),
            challenge: 0,
            connected_oob: false,
            netchan: None,
            history: SnapshotHistory::default(),
            server_id: 0,
            client_num: -1,
            checksum_feed: 0,
            server_message_sequence: 0,
            server_command_sequence: 0,
            server_commands: vec![Vec::new(); MAX_RELIABLE_COMMANDS],
            reliable_sequence: 0,
            reliable_acknowledge: 0,
            reliable_commands: vec![String::new(); MAX_RELIABLE_COMMANDS],
            configstrings: BTreeMap::new(),
            gamestate_received: false,
            protocol_profile: None,
            snapshots: Vec::new(),
            max_rx_datagram_bytes: 0,
            rx_payload: Vec::with_capacity(MAX_MSGLEN),
        }
    }

    fn send_getchallenge(&self) {
        self.socket
            .send_to(&build_getchallenge(), self.server_addr)
            .expect("send getchallenge");
    }

    fn send_connect(&self) {
        let mut info = InfoString::new();
        info.set("protocol", &PROTOCOL_VERSION.to_string()).unwrap();
        info.set("qport", &self.qport.to_string()).unwrap();
        info.set("challenge", &self.challenge.to_string()).unwrap();
        info.set("name", &format!("Swarm{:03}", self.index))
            .unwrap();
        info.set("rate", "100000").unwrap();
        info.set("snaps", "20").unwrap();
        info.set("cl_guid", &format!("{:016X}BEEF", self.index))
            .unwrap();
        let etgold = format_etgold_userinfo(
            ETGOLD_CLIENT_VERSION,
            EtGoldCapabilities::CLIENT_CAPABILITIES | EtGoldCapabilities::NATIVE_PROTOCOL,
        );
        info.set(ETGOLD_USERINFO_KEY, &etgold).unwrap();
        let pkt = build_connect_packet(&info).expect("build connect packet");
        self.socket
            .send_to(&pkt, self.server_addr)
            .expect("send connect packet");
    }

    fn queue_reliable(&mut self, cmd: String) {
        self.reliable_sequence = self.reliable_sequence.wrapping_add(1);
        let slot = (self.reliable_sequence as usize) & (MAX_RELIABLE_COMMANDS - 1);
        self.reliable_commands[slot] = cmd;
    }

    fn send_packet(&mut self, cmd: Option<UserCmd>) {
        let Some(netchan) = self.netchan.as_mut() else {
            return;
        };
        let mut writer = MsgWriter::new(MAX_MSGLEN);
        writer.set_bitstream();
        writer.set_strip_high_ascii(ProtocolProfile::EtGoldNative.strip_high_ascii());
        writer.write_long(self.server_id).unwrap();
        writer.write_long(self.server_message_sequence).unwrap();
        writer.write_long(self.server_command_sequence).unwrap();

        let first_unacked = i64::from(self.reliable_acknowledge) + 1;
        for seq in first_unacked..=i64::from(self.reliable_sequence) {
            let seq = seq as i32;
            let cmd_text = &self.reliable_commands[(seq as usize) & (MAX_RELIABLE_COMMANDS - 1)];
            writer.write_byte(ClcOp::ClientCommand as u8).unwrap();
            writer.write_long(seq).unwrap();
            writer.write_string(cmd_text).unwrap();
        }

        if let Some(ucmd) = cmd {
            let need_no_delta = self
                .snapshots
                .last()
                .is_none_or(|s| !s.valid || s.message_num != self.server_message_sequence);
            writer
                .write_byte(if need_no_delta {
                    ClcOp::MoveNoDelta as u8
                } else {
                    ClcOp::Move as u8
                })
                .unwrap();
            writer.write_byte(1).unwrap();
            let last_srv = &self.server_commands
                [(self.server_command_sequence as usize) & (MAX_RELIABLE_COMMANDS - 1)];
            let key = self.checksum_feed
                ^ self.server_message_sequence
                ^ msg_hash_key(
                    last_srv,
                    32,
                    ProtocolProfile::EtGoldNative.strip_high_ascii(),
                );
            write_delta_usercmd_key(&mut writer, key, &UserCmd::default(), &ucmd).unwrap();
        }

        writer.write_byte(ClcOp::Eof as u8).unwrap();

        let server_cmds = &self.server_commands;
        netchan_encode_from_header(
            writer.as_bytes_mut(),
            self.challenge,
            ProtocolProfile::EtGoldNative.strip_high_ascii(),
            |rel_ack| server_cmds[(rel_ack as usize) & (MAX_RELIABLE_COMMANDS - 1)].as_slice(),
        )
        .unwrap();

        let dgrams = netchan.transmit_all(writer.as_bytes()).unwrap();
        for dgram in dgrams {
            assert!(
                dgram.len() <= MAX_PACKETLEN,
                "client {} outgoing packet {} > MAX_PACKETLEN",
                self.index,
                dgram.len()
            );
            self.socket
                .send_to(&dgram, self.server_addr)
                .expect("send netchan datagram");
        }
    }

    fn poll(&mut self) {
        let mut buf = [0_u8; MAX_PACKETLEN + 256];
        while let Some((len, from)) = self.socket.try_recv_from(&mut buf).expect("try_recv_from") {
            assert!(
                len <= MAX_PACKETLEN,
                "client {} received datagram {} bytes > MTU {MAX_PACKETLEN}",
                self.index,
                len
            );
            self.max_rx_datagram_bytes = self.max_rx_datagram_bytes.max(len);
            let pkt = &buf[..len];

            if !self.connected_oob {
                if self.challenge == 0
                    && let Ok(ch) = parse_challenge_response(pkt)
                {
                    self.challenge = ch.challenge;
                    continue;
                }
                if matches!(
                    parse_oob_packet(pkt, from, 0),
                    Ok(OobPacket::ConnectResponse)
                ) {
                    self.connected_oob = true;
                    self.netchan = Some(Netchan::new_client(self.qport));
                    self.send_packet(None);
                    continue;
                }
            }

            let Some(netchan) = self.netchan.as_mut() else {
                continue;
            };
            let Some(header) = netchan
                .process_into(pkt, &mut self.rx_payload)
                .expect("netchan process")
            else {
                continue;
            };
            let seq = header.sequence;
            let rel_cmds = &self.reliable_commands;
            netchan_decode_from_header(
                &mut self.rx_payload,
                self.challenge,
                seq,
                ProtocolProfile::EtGoldNative.strip_high_ascii(),
                |rel_ack| rel_cmds[(rel_ack as usize) & (MAX_RELIABLE_COMMANDS - 1)].as_str(),
            )
            .expect("netchan decode");
            self.server_message_sequence = seq;

            let mut reader = MsgReader::new(&self.rx_payload);
            let msg = parse_server_message(
                &mut reader,
                seq,
                &mut self.server_command_sequence,
                &mut self.history,
                ProtocolProfile::EtGoldNative,
            )
            .expect("parse server message");
            self.reliable_acknowledge = msg.reliable_acknowledge.min(self.reliable_sequence);

            let mut send_cp = false;
            for ev in msg.events {
                match ev {
                    ServerEvent::Gamestate(gs) => {
                        self.server_id = gs.server_id();
                        self.client_num = gs.client_num;
                        self.checksum_feed = gs.checksum_feed;
                        self.protocol_profile = gs.protocol_profile();
                        self.configstrings = gs.configstrings.clone();
                        self.gamestate_received = true;
                        self.queue_reliable(format!(
                            "cp {} @ {}",
                            self.server_id, self.checksum_feed
                        ));
                        send_cp = true;
                    }
                    ServerEvent::ServerCommand {
                        sequence,
                        command,
                        raw,
                    } => {
                        let slot = (sequence as usize) & (MAX_RELIABLE_COMMANDS - 1);
                        self.server_commands[slot] = raw;
                        if let Some(rest) = command.strip_prefix("cs ")
                            && let Some((idx_str, val_raw)) = rest.split_once(' ')
                            && let Ok(idx) = idx_str.parse::<u16>()
                        {
                            let val = val_raw.trim().trim_matches('"').to_owned();
                            if val.is_empty() {
                                self.configstrings.remove(&idx);
                            } else {
                                self.configstrings.insert(idx, val);
                            }
                        }
                    }
                    ServerEvent::Snapshot(snap) => {
                        self.snapshots.push(snap);
                    }
                    ServerEvent::Download(_) => {}
                }
            }
            if send_cp {
                self.send_packet(None);
            }
        }
    }

    fn latest_snap(&self) -> Option<&Snapshot> {
        self.snapshots.last()
    }
}

fn temp_test_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    std::env::temp_dir().join(format!(
        "etgold_swarm_{tag}_{}_{}",
        std::process::id(),
        nanos
    ))
}

fn make_box_brush(mins: [f32; 3], maxs: [f32; 3]) -> EgwCollisionBrush {
    EgwCollisionBrush {
        mins,
        maxs,
        contents: CONTENTS_SOLID,
        planes: vec![
            EgwBrushPlane {
                normal: [-1.0, 0.0, 0.0],
                dist: -mins[0],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [1.0, 0.0, 0.0],
                dist: maxs[0],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, -1.0, 0.0],
                dist: -mins[1],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 1.0, 0.0],
                dist: maxs[1],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, -1.0],
                dist: -mins[2],
                surface_flags: 0,
            },
            EgwBrushPlane {
                normal: [0.0, 0.0, 1.0],
                dist: maxs[2],
                surface_flags: 0,
            },
        ],
    }
}

fn write_egw_map(
    root: &Path,
    map_name: &str,
    entity_string: &str,
    brushes: Vec<EgwCollisionBrush>,
) {
    let etmain = root.join("etmain");
    let map_sub = etmain.join(format!("maps/{map_name}"));
    fs::create_dir_all(&map_sub).expect("create map subdir");

    let res = 17_u32;
    let tile = EgwHeightfieldTile {
        origin_xy: [-4096.0, -4096.0],
        tile_size: 8192.0,
        resolution: res,
        min_z: -64.0,
        max_z: 64.0,
        height_path: format!("maps/{map_name}/tile_0.ehf"),
        splat_path: None,
        surface_flags: 0,
        material_layers: Vec::new(),
        layer_surface_flags: Vec::new(),
    };
    let data = EgwHeightfieldTileData {
        width: res,
        height: res,
        min_z: -64.0,
        max_z: 64.0,
        samples: vec![u16::MAX / 2; (res * res) as usize],
    };
    fs::write(etmain.join(&tile.height_path), data.encode_ehf()).expect("write ehf");

    let manifest = EgwManifest {
        version: EGW_FORMAT_VERSION,
        name: map_name.to_owned(),
        world_mins: [-4096.0, -4096.0, -128.0],
        world_maxs: [4096.0, 4096.0, 2048.0],
        navmesh_path: None,
        grass_mask_path: None,
        entity_string: entity_string.to_owned(),
        territory_links: Vec::new(),
        interior_lightmaps: Vec::new(),
        sun: EgwSunLight::default(),
        probe_volume: None,
        command_map: None,
        tiles: vec![tile],
        instances: Vec::new(),
        collision_brushes: brushes,
        inline_models: Vec::new(),
        portal_areas: Vec::new(),
        bsp_prefabs: Vec::new(),
        territories: Vec::new(),
        materials: Vec::new(),
        grass_layers: Vec::new(),
    };
    let text = manifest.to_manifest_string().expect("serialize egw");
    fs::write(etmain.join(format!("maps/{map_name}.egw")), text).expect("write egw");
}

fn swarm_server_config(root: PathBuf, max_clients: usize) -> ServerConfig {
    ServerConfig {
        bind_addr: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0),
        hostname: "ETGold Swarm Test".to_owned(),
        fs_basepath: root.clone(),
        fs_homepath: root,
        max_clients,
        max_entities: etgold_net::NATIVE_MAX_GENTITIES,
        sv_max_clients_per_ip: 0,
        sv_max_rate: 0,
        sv_pure: false,
        client_timeout: Duration::from_secs(600),
        zombie_timeout: Duration::from_secs(10),
        ..ServerConfig::default()
    }
}

fn connect_clients_in_waves(
    server: &mut DedicatedServer,
    total_clients: usize,
    now: &mut Instant,
    level_time_ms: &mut i32,
) -> Vec<LoopbackClient> {
    const WAVE_SIZE: usize = 16;
    let addr = server.local_addr();
    let mut clients: Vec<LoopbackClient> = Vec::with_capacity(total_clients);

    for wave_start in (0..total_clients).step_by(WAVE_SIZE) {
        if wave_start > 0 {
            // Advance simulated clock past CHALLENGE_TTL (30s) so 127.0.0.1's 16-entry
            // ChallengeTable window rotates cleanly without sleeping wall-clock time.
            *now += Duration::from_secs(31);
            for c in &mut clients {
                c.send_packet(None);
            }
            *level_time_ms += 50;
            server.tick(50, *now).expect("keepalive tick");
            for c in &mut clients {
                c.poll();
            }
        }

        let wave_end = (wave_start + WAVE_SIZE).min(total_clients);
        let mut wave: Vec<LoopbackClient> = (wave_start..wave_end)
            .map(|i| LoopbackClient::bind(i, addr))
            .collect();

        for c in &wave {
            c.send_getchallenge();
        }
        *now += Duration::from_millis(50);
        *level_time_ms += 50;
        server.tick(50, *now).expect("challenge tick");
        for c in &mut wave {
            c.poll();
            assert_ne!(c.challenge, 0, "client {} failed to get challenge", c.index);
            c.send_connect();
        }

        *now += Duration::from_millis(50);
        *level_time_ms += 50;
        server.tick(50, *now).expect("connect tick");
        for c in &mut wave {
            c.poll();
            assert!(c.connected_oob, "client {} failed connectResponse", c.index);
        }

        // Pump Netchan gamestate fragments + `cp` + initial snapshot for this wave.
        for _ in 0..24 {
            *now += Duration::from_millis(50);
            *level_time_ms += 50;
            server.tick(50, *now).expect("gamestate/snapshot tick");
            for c in &mut clients {
                c.poll();
            }
            for c in &mut wave {
                c.poll();
            }
            if wave
                .iter()
                .all(|c| c.gamestate_received && c.snapshots.iter().any(|s| s.valid))
            {
                break;
            }
        }
        for c in &wave {
            assert!(c.gamestate_received, "client {} missing gamestate", c.index);
            assert!(
                c.snapshots.iter().any(|s| s.valid),
                "client {} missing initial snapshot",
                c.index
            );
        }

        // Activate this wave (Primed -> Active) by sending an initial UserCmd so `client_begin`
        // publishes `CS_PLAYERS` / `CS_PLAYERS_EXT` per wave without overflowing the 64-slot
        // reliable command buffer when all 128 clients connect.
        let begin_cmd_time = *level_time_ms + 50;
        for c in &mut wave {
            c.send_packet(Some(UserCmd {
                server_time: begin_cmd_time,
                ..UserCmd::default()
            }));
        }
        *now += Duration::from_millis(50);
        *level_time_ms += 50;
        server.tick(50, *now).expect("wave activate tick");
        for c in &mut clients {
            c.poll();
        }
        for c in &mut wave {
            c.poll();
        }

        clients.extend(wave);
        // Drain any fragmented `cs` broadcasts and acknowledge reliable commands emitted during
        // this wave before starting the next.
        for _ in 0..3 {
            for c in &mut clients {
                c.send_packet(None);
            }
            *now += Duration::from_millis(50);
            *level_time_ms += 50;
            server.tick(50, *now).expect("ack tick");
            for c in &mut clients {
                c.poll();
            }
        }
    }

    clients
}

#[test]
fn native_128_client_egw_swarm_mtu_cs_players_ext_and_los_occlusion() {
    let root = temp_test_dir("128_clients");
    // Thick solid wall at x = [-128, 128] separating Axis (-1200) and Allies (+1200).
    let wall = make_box_brush([-128.0, -4096.0, -128.0], [128.0, 4096.0, 1536.0]);
    let entities = concat!(
        "{\n\"classname\" \"worldspawn\"\n}\n",
        "{\n\"classname\" \"team_CTF_redspawn\"\n\"origin\" \"-1200 0 32\"\n\"angle\" \"180\"\n}\n",
        "{\n\"classname\" \"team_CTF_bluespawn\"\n\"origin\" \"1200 0 32\"\n\"angle\" \"0\"\n}\n",
    );
    write_egw_map(&root, "iron_valley", entities, vec![wall]);

    let mut server = DedicatedServer::bind(swarm_server_config(root.clone(), NATIVE_MAX_CLIENTS))
        .expect("bind 128-slot server");
    let desc = server.map_descriptor("iron_valley");
    assert!(desc.is_egw_world);
    server.load_map_from_vfs(&desc).expect("load iron_valley");

    let mut now = Instant::now();
    let mut level_time_ms = 300;
    let mut clients = connect_clients_in_waves(
        &mut server,
        NATIVE_MAX_CLIENTS,
        &mut now,
        &mut level_time_ms,
    );
    assert_eq!(clients.len(), NATIVE_MAX_CLIENTS);

    // Verify all 128 slots 0..127 are assigned, EtGoldNative profile is active, and
    // CS_PLAYERS (0..63) + CS_PLAYERS_EXT (64..127) are populated.
    let mut seen_slots = HashSet::with_capacity(NATIVE_MAX_CLIENTS);
    for c in &clients {
        assert_eq!(c.protocol_profile, Some(ProtocolProfile::EtGoldNative));
        assert!((0..NATIVE_MAX_CLIENTS as i32).contains(&c.client_num));
        seen_slots.insert(c.client_num);
    }
    assert_eq!(seen_slots.len(), NATIVE_MAX_CLIENTS);

    let last_client = clients.last().expect("slot 127");
    for slot in 0..CLASSIC_MAX_CLIENTS {
        let idx = player_configstring_index(slot).unwrap();
        assert_eq!(idx, CS_PLAYERS + slot as u16);
        assert!(
            last_client
                .configstrings
                .get(&idx)
                .is_some_and(|v| !v.is_empty()),
            "missing CS_PLAYERS entry for slot {slot}"
        );
    }
    for slot in CLASSIC_MAX_CLIENTS..NATIVE_MAX_CLIENTS {
        let idx = player_configstring_index(slot).unwrap();
        assert_eq!(idx, CS_PLAYERS_EXT + (slot - CLASSIC_MAX_CLIENTS) as u16);
        assert!(
            last_client
                .configstrings
                .get(&idx)
                .is_some_and(|v| !v.is_empty()),
            "missing CS_PLAYERS_EXT entry for slot {slot}"
        );
    }

    // Stream 6 live 20 Hz usercmd + snapshot ticks across all 128 clients.
    for tick_idx in 0..6_i32 {
        let cmd_time = level_time_ms + 50;
        for c in &mut clients {
            let yaw = if c.index.is_multiple_of(2) {
                180.0
            } else {
                0.0
            };
            let cmd = UserCmd {
                server_time: cmd_time,
                forward_move: if tick_idx % 2 == 0 { 40 } else { -40 },
                right_move: if (c.index + tick_idx as usize).is_multiple_of(2) {
                    32
                } else {
                    -32
                },
                angles: [0, i32::from(angle2short(yaw)), 0],
                ..UserCmd::default()
            };
            c.send_packet(Some(cmd));
        }
        now += Duration::from_millis(50);
        level_time_ms += 50;
        server.tick(50, now).expect("swarm simulation tick");
        for c in &mut clients {
            c.poll();
        }
    }

    // Verify MTU-bounded packets, live snapshots, and strict hidden-enemy LOS occlusion:
    // even slots (Axis at x=-1200) and odd slots (Allies at x=+1200) never see each other
    // across the solid wall at x=[-128, 128].
    for c in &clients {
        assert!(
            c.max_rx_datagram_bytes > 0 && c.max_rx_datagram_bytes <= MAX_PACKETLEN,
            "client {} max datagram {} out of MTU bounds",
            c.index,
            c.max_rx_datagram_bytes
        );
        let snap = c.latest_snap().expect("client received snapshots");
        assert!(snap.valid);
        let my_parity = c.client_num % 2;
        for ent in &snap.entities {
            if (0..NATIVE_MAX_CLIENTS as i32).contains(&ent.number) {
                assert_eq!(
                    ent.number % 2,
                    my_parity,
                    "hidden enemy slot {} leaked into slot {} snapshot across solid wall",
                    ent.number,
                    c.client_num
                );
            }
        }
    }

    server.shutdown(now);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn native_multi_crew_vehicle_combat_over_loopback_udp() {
    let root = temp_test_dir("tank_crew");
    let entities = concat!(
        "{\n\"classname\" \"worldspawn\"\n}\n",
        "{\n\"classname\" \"team_CTF_redspawn\"\n\"origin\" \"-580 0 16\"\n\"angle\" \"0\"\n}\n",
        "{\n\"classname\" \"team_CTF_bluespawn\"\n\"origin\" \"660 0 16\"\n\"angle\" \"180\"\n}\n",
        "{\n\"classname\" \"vehicle_spawn\"\n\"vehicle_type\" \"tank\"\n\"team\" \"axis\"\n",
        "\"origin\" \"-520 0 16\"\n\"angle\" \"0\"\n\"respawn_time\" \"2\"\n}\n",
    );
    write_egw_map(&root, "iron_valley", entities, Vec::new());

    let mut server = DedicatedServer::bind(swarm_server_config(root.clone(), NATIVE_MAX_CLIENTS))
        .expect("bind iron_valley server");
    let desc = server.map_descriptor("iron_valley");
    server.load_map_from_vfs(&desc).expect("load iron_valley");

    let mut now = Instant::now();
    let _ = server.execute_console_command("set g_forcerespawn -1", now);
    let _ = server.execute_console_command("set gamestate 0", now);
    let mut level_time_ms = 300;
    // Slots 0 and 2 -> Axis near the Axis Tank; slots 1 and 3 -> Allies across the arena.
    let mut clients = connect_clients_in_waves(&mut server, 4, &mut now, &mut level_time_ms);

    // Fresh humans connect as spectators on Native hosts; join Axis (0, 2) and Allies (1, 3)
    // and tick twice so `g_forcerespawn -1` deploys everyone at their team spawns.
    for (idx, c) in clients.iter_mut().enumerate() {
        let team = if idx % 2 == 0 { "r" } else { "b" };
        c.queue_reliable(format!("team {team}"));
        c.send_packet(None);
    }
    for _ in 0..2 {
        now += Duration::from_millis(50);
        level_time_ms += 50;
        server.tick(50, now).expect("team join and deploy tick");
        for c in &mut clients {
            c.poll();
        }
    }

    // 1. Prime `prev_activate_down = false` on tick 0, then pulse `+activate` on tick 1 so
    //    slot 0 boards Tank Seat 0 (Driver/Main Cannon) and slot 2 boards Tank Seat 1 (Top MG).
    for c in &mut clients {
        c.send_packet(Some(UserCmd {
            server_time: level_time_ms + 50,
            ..UserCmd::default()
        }));
    }
    now += Duration::from_millis(50);
    level_time_ms += 50;
    server.tick(50, now).expect("pre-activate tick");
    for c in &mut clients {
        c.poll();
    }

    // Slot 0 boards first -> gets seat 0; tick once so slot 0 claims driver seat deterministically.
    clients[0].send_packet(Some(UserCmd {
        server_time: level_time_ms + 50,
        buttons: buttons::BUTTON_ACTIVATE,
        ..UserCmd::default()
    }));
    now += Duration::from_millis(50);
    level_time_ms += 50;
    server.tick(50, now).expect("driver board tick");
    for c in &mut clients {
        c.poll();
    }

    // Slot 2 boards second -> gets seat 1 (Top MG Gunner).
    clients[2].send_packet(Some(UserCmd {
        server_time: level_time_ms + 50,
        buttons: buttons::BUTTON_ACTIVATE,
        ..UserCmd::default()
    }));
    now += Duration::from_millis(50);
    level_time_ms += 50;
    server.tick(50, now).expect("gunner board tick");
    for c in &mut clients {
        c.poll();
    }

    let seat0 = decode_player_vehicle_seat(&clients[0].latest_snap().unwrap().player_state)
        .expect("slot 0 seated in tank");
    let seat2 = decode_player_vehicle_seat(&clients[2].latest_snap().unwrap().player_state)
        .expect("slot 2 seated in tank");
    assert_eq!(seat0.seat_index, 0);
    assert_eq!(seat2.seat_index, 1);
    assert_eq!(seat0.vehicle_entity_num, seat2.vehicle_entity_num);

    let initial_tank = clients[0]
        .latest_snap()
        .unwrap()
        .entities
        .iter()
        .find(|e| e.number == seat0.vehicle_entity_num && e.e_type == ET_VEHICLE)
        .and_then(VehicleNetState::from_entity_state)
        .expect("ET_VEHICLE entity in snapshot");
    let start_origin = initial_tank.origin;

    // 2. Drive forward, rotate turret, fire main cannon (slot 0) and sweep + fire Top MG (slot 2).
    let mut saw_cannon_fire = false;
    let mut saw_mg_fire = false;
    let mut final_tank: Option<VehicleNetState> = None;

    for step in 0..10_i32 {
        let cmd_time = level_time_ms + 50;
        clients[0].send_packet(Some(UserCmd {
            server_time: cmd_time,
            forward_move: 127,
            buttons: buttons::BUTTON_ATTACK,
            angles: [0, i32::from(angle2short(15.0 + step as f32 * 2.0)), 0],
            ..UserCmd::default()
        }));
        clients[2].send_packet(Some(UserCmd {
            server_time: cmd_time,
            buttons: buttons::BUTTON_ATTACK,
            angles: [
                i32::from(angle2short(-4.0)),
                i32::from(angle2short(30.0 + step as f32 * 5.0)),
                0,
            ],
            ..UserCmd::default()
        }));
        now += Duration::from_millis(50);
        level_time_ms += 50;
        server.tick(50, now).expect("vehicle combat tick");
        for c in &mut clients {
            c.poll();
        }
        if let Some(tank) = clients[0]
            .latest_snap()
            .and_then(|s| {
                s.entities
                    .iter()
                    .find(|e| e.number == seat0.vehicle_entity_num)
            })
            .and_then(VehicleNetState::from_entity_state)
        {
            if tank.cannon_firing || (tank.cannon_reload_byte < 255) {
                saw_cannon_fire = true;
            }
            if tank.mg_firing || tank.top_mg_heat > 0 {
                saw_mg_fire = true;
            }
            final_tank = Some(tank);
        }
    }

    let tank = final_tank.expect("final tank state observed in UDP snapshot");
    assert!(
        tank.origin.distance(start_origin) > 20.0,
        "tank did not drive forward: start={start_origin:?} end={:?}",
        tank.origin
    );
    assert_eq!(tank.occupants[0], Some(0));
    assert_eq!(tank.occupants[1], Some(2));
    assert!(saw_cannon_fire, "main cannon firing not observed over UDP");
    assert!(saw_mg_fire, "top MG firing not observed over UDP");

    // Verify `PlayerVehicleSeat` matches the tank's entity number cleanly.
    assert_eq!(
        PlayerVehicleSeat {
            vehicle_entity_num: tank.entity_num,
            seat_index: 0,
        },
        seat0
    );

    server.shutdown(now);
    let _ = fs::remove_dir_all(&root);
}
