//! High-level Protocol 84 / ET:Legacy `NetClient` state machine, reliable command queue, and
//! redundant `clc_move` / `usercmd_t` packet builder (`client/cl_main.c`, `client/cl_input.c`).

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use etgold_cvar::InfoString;
use etgold_vfs::{PureState, Vfs};
use serde::{Deserialize, Serialize};
use tracing::{debug, trace, warn};

use crate::error::NetError;
use crate::msg::{MAX_MSGLEN, MsgReader, MsgWriter, msg_hash_key};
use crate::netchan::{Netchan, netchan_decode_from_header, netchan_encode_from_header};
use crate::oob::{
    ChallengeResponse, OobPacket, ServerInfo, ServerStatus, build_connect_packet,
    build_getchallenge, build_getinfo, build_getservers_84, build_getstatus, is_oob_packet,
    parse_getservers_response, parse_info_response, parse_oob_packet, parse_status_response,
};
use crate::protocol::{
    CMD_BACKUP, CMD_MASK, ClcOp, MAX_PACKET_USERCMDS, MAX_RELIABLE_COMMANDS, PACKET_BACKUP,
    PACKET_MASK, ProtocolProfile, UserCmd, write_delta_usercmd_key,
};
use crate::server_cmd::{ServerCommandAction, ServerCommandFilter};
use crate::snapshot::{
    DownloadMessage, Gamestate, ServerEvent, Snapshot, SnapshotHistory, parse_server_message,
};
use crate::transport::{UdpTransport, UdpTransportConfig};

/// Default handshake retransmit interval matching id Tech 3 `RETRANSMIT_TIMEOUT` (3 seconds).
pub const DEFAULT_RETRANSMIT_INTERVAL: Duration = Duration::from_secs(3);

/// Client connection lifecycle state (`connstate_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ConnectionState {
    /// No active server connection (`CA_DISCONNECTED`).
    Disconnected,
    /// Sent `getchallenge`, awaiting `challengeResponse` (`CA_CONNECTING`).
    Challenging,
    /// Sent Huffman-compressed `connect`, awaiting `connectResponse` (`CA_CHALLENGING`).
    Connecting,
    /// Netchan established, awaiting `svc_gamestate` (`CA_CONNECTED`).
    Connected,
    /// Gamestate received and `cp` pure handshake pending/sent, awaiting first snapshot (`CA_PRIMED`).
    Primed,
    /// Receiving live world snapshots and streaming `usercmd_t` (`CA_ACTIVE`).
    Active,
}

/// Configuration for [`NetClient`].
#[derive(Debug, Clone)]
pub struct NetClientConfig {
    /// Target Protocol 84 dialect (`Et260b` or `EtLegacy`).
    pub profile: ProtocolProfile,
    /// Base client userinfo (`name`, `rate`, `snaps`, `cl_wwwDownload`, etc.).
    pub userinfo: InfoString,
    /// Client Netchan `qport` (`net_qport`).
    pub qport: u16,
    /// Redundant `usercmd_t` packet duplication count (`cl_packetdup`, clamped `0..=5`).
    pub packet_dup: usize,
    /// Handshake OOB retransmit interval (`getchallenge` / `connect`).
    pub retransmit_interval: Duration,
    /// Automatically queue `"cp <server_id>"` upon receiving `svc_gamestate` (set to `false` when
    /// supplying `sv_pure 1` pak checksums via [`NetClient::send_cp_from_vfs`]).
    pub auto_send_cp: bool,
    /// UDP socket configuration.
    pub transport: UdpTransportConfig,
}

impl Default for NetClientConfig {
    fn default() -> Self {
        let mut userinfo = InfoString::new();
        let _ = userinfo.set("name", "ETGoldPlayer");
        let _ = userinfo.set("rate", "25000");
        let _ = userinfo.set("snaps", "20");
        let _ = userinfo.set("cl_punkbuster", "0");
        let _ = userinfo.set("cl_anonymous", "0");
        let _ = userinfo.set("cl_wwwDownload", "1");
        let _ = userinfo.set("cl_guid", "E7601D00000000000000000000000001");
        let _ = userinfo.set("cg_uinfo", "13 0 30");

        Self {
            profile: ProtocolProfile::EtLegacy,
            userinfo,
            qport: 27961,
            packet_dup: 1,
            retransmit_interval: DEFAULT_RETRANSMIT_INTERVAL,
            auto_send_cp: true,
            transport: UdpTransportConfig::default(),
        }
    }
}

/// Events produced by [`NetClient::poll`].
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum ClientEvent {
    /// Connection state machine transitioned.
    StateChanged {
        /// Prior state.
        from: ConnectionState,
        /// New state.
        to: ConnectionState,
    },
    /// Server replied with a challenge token.
    ChallengeReceived(ChallengeResponse),
    /// Server delivered a full gamestate (`svc_gamestate`).
    Gamestate(Gamestate),
    /// Reliable server command for the cgame (`svc_serverCommand` after `CL_GetServerCommand`).
    ///
    /// Engine-only commands (`bcs0`/`bcs1`, `//` comments, `popup`) are not emitted; a completed
    /// `bcs0`/`bcs1`/`bcs2` sequence is emitted once as a synthetic `cs <index> "<value>"`.
    ServerCommand {
        /// Monotonic server command sequence number.
        sequence: i32,
        /// Command text.
        command: String,
    },
    /// Download block or WWW redirect (`svc_download`).
    Download(DownloadMessage),
    /// World snapshot decoded (`svc_snapshot`).
    Snapshot(Snapshot),
    /// Non-handshake or informational OOB packet received.
    Oob(OobPacket),
    /// Server disconnected the client (OOB or reliable `disconnect`).
    Disconnected(Option<String>),
}

#[derive(Debug, Clone, Copy, Default)]
struct OutPacket {
    cmd_number: i32,
    server_time: i32,
    sent_at: Option<Instant>,
}

/// High-level Protocol 84 / ET:Legacy UDP network client.
#[derive(Debug)]
pub struct NetClient {
    transport: UdpTransport,
    config: NetClientConfig,
    state: ConnectionState,
    server_addr: Option<SocketAddr>,
    netchan: Option<Netchan>,

    challenge: i32,
    only_visible_clients: bool,
    server_id: i32,
    client_num: i32,
    checksum_feed: i32,

    /// Sequence number of the last server Netchan packet processed.
    server_message_sequence: i32,
    /// Sequence number of the last reliable server command received.
    server_command_sequence: i32,
    /// Ring buffer of received server commands (`MAX_RELIABLE_COMMANDS = 256`).
    server_commands: Vec<String>,
    /// Engine-side server command handling (`bcs` reassembly, lost command detection).
    server_command_filter: ServerCommandFilter,

    /// Last reliable client command sequence queued by us.
    reliable_sequence: i32,
    /// Last reliable client command sequence acknowledged by the server.
    reliable_acknowledge: i32,
    /// Ring buffer of sent reliable client commands (`MAX_RELIABLE_COMMANDS = 256`).
    reliable_commands: Vec<String>,

    snapshot_history: SnapshotHistory,
    latest_gamestate: Option<Gamestate>,

    usercmds: Vec<UserCmd>,
    cmd_number: i32,
    out_packets: Vec<OutPacket>,

    last_handshake_send: Instant,
    last_packet_sent: Instant,
    last_packet_recv: Instant,
    recv_buf: Vec<u8>,
}

impl NetClient {
    /// Create a new disconnected [`NetClient`] bound to `bind_addr`.
    pub fn new(bind_addr: SocketAddr, config: NetClientConfig) -> Result<Self, NetError> {
        let transport = UdpTransport::bind(bind_addr, config.transport.clone())?;
        let now = Instant::now();
        Ok(Self {
            transport,
            config,
            state: ConnectionState::Disconnected,
            server_addr: None,
            netchan: None,
            challenge: 0,
            only_visible_clients: false,
            server_id: 0,
            client_num: -1,
            checksum_feed: 0,
            server_message_sequence: 0,
            server_command_sequence: 0,
            server_commands: vec![String::new(); MAX_RELIABLE_COMMANDS],
            server_command_filter: ServerCommandFilter::new(),
            reliable_sequence: 0,
            reliable_acknowledge: 0,
            reliable_commands: vec![String::new(); MAX_RELIABLE_COMMANDS],
            snapshot_history: SnapshotHistory::new(),
            latest_gamestate: None,
            usercmds: vec![UserCmd::default(); CMD_BACKUP],
            cmd_number: 0,
            out_packets: vec![OutPacket::default(); PACKET_BACKUP],
            last_handshake_send: now,
            last_packet_sent: now,
            last_packet_recv: now,
            recv_buf: vec![0u8; MAX_MSGLEN],
        })
    }

    /// Create a new disconnected IPv4 [`NetClient`] on an ephemeral local port (`0.0.0.0:0`).
    pub fn bind_ephemeral(config: NetClientConfig) -> Result<Self, NetError> {
        Self::new(SocketAddr::from(([0, 0, 0, 0], 0)), config)
    }

    /// Return the local UDP socket address.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.transport.local_addr()
    }

    /// Return the current [`ConnectionState`].
    #[must_use]
    pub fn state(&self) -> ConnectionState {
        self.state
    }

    /// Return the active remote server address, if connecting or connected.
    #[must_use]
    pub fn server_addr(&self) -> Option<SocketAddr> {
        self.server_addr
    }

    /// Return the current client configuration.
    #[must_use]
    pub fn config(&self) -> &NetClientConfig {
        &self.config
    }

    /// Mutable access to client configuration (e.g. to update userinfo before [`Self::connect`]).
    pub fn config_mut(&mut self) -> &mut NetClientConfig {
        &mut self.config
    }

    /// Return the server challenge issued during the handshake.
    #[must_use]
    pub fn challenge(&self) -> i32 {
        self.challenge
    }

    /// Return whether the server requested `onlyVisibleClients`.
    #[must_use]
    pub fn only_visible_clients(&self) -> bool {
        self.only_visible_clients
    }

    /// Return the active `sv_serverid` from the latest gamestate.
    #[must_use]
    pub fn server_id(&self) -> i32 {
        self.server_id
    }

    /// Return our assigned client slot (`0..63`) or `-1` before gamestate.
    #[must_use]
    pub fn client_num(&self) -> i32 {
        self.client_num
    }

    /// Return the server's `checksum_feed` from the latest gamestate.
    #[must_use]
    pub fn checksum_feed(&self) -> i32 {
        self.checksum_feed
    }

    /// Borrow the underlying [`Netchan`], once established (`Connected` and later).
    #[must_use]
    pub fn netchan(&self) -> Option<&Netchan> {
        self.netchan.as_ref()
    }

    /// Borrow the 32-entry [`SnapshotHistory`].
    #[must_use]
    pub fn snapshot_history(&self) -> &SnapshotHistory {
        &self.snapshot_history
    }

    /// Borrow the latest received [`Gamestate`], if any.
    #[must_use]
    pub fn gamestate(&self) -> Option<&Gamestate> {
        self.latest_gamestate.as_ref()
    }

    /// Borrow the latest valid [`Snapshot`], if any.
    #[must_use]
    pub fn latest_snapshot(&self) -> Option<&Snapshot> {
        self.snapshot_history.latest()
    }

    /// Time elapsed since the last packet was received from the server.
    #[must_use]
    pub fn time_since_last_recv(&self) -> Duration {
        self.last_packet_recv.elapsed()
    }

    /// Time elapsed since the last packet was sent to the server.
    #[must_use]
    pub fn time_since_last_send(&self) -> Duration {
        self.last_packet_sent.elapsed()
    }

    /// Estimated round-trip ping in milliseconds computed from the latest snapshot's
    /// `player_state.command_time` against our sent packet ring (`CL_ParseSnapshot`).
    #[must_use]
    pub fn estimated_ping_ms(&self) -> Option<u32> {
        let netchan = self.netchan.as_ref()?;
        let snap = self.snapshot_history.latest()?;
        let cmd_time = snap.player_state.command_time;
        for i in 0..PACKET_BACKUP {
            let idx = ((netchan.outgoing_sequence - 1 - i as i32) as usize) & PACKET_MASK;
            let pkt = self.out_packets[idx];
            if let Some(sent_at) = pkt.sent_at
                && cmd_time >= pkt.server_time
            {
                return Some(sent_at.elapsed().as_millis() as u32);
            }
        }
        None
    }

    /// Initiate a Protocol 84 connection handshake to `server_addr`.
    ///
    /// Transitions to [`ConnectionState::Challenging`] and immediately sends `getchallenge`.
    pub fn connect(&mut self, server_addr: SocketAddr) -> Result<(), NetError> {
        self.reset_session();
        self.server_addr = Some(server_addr);
        self.state = ConnectionState::Challenging;
        self.send_getchallenge()?;
        Ok(())
    }

    /// Disconnect from the current server, sending a reliable `"disconnect"` command if connected.
    pub fn disconnect(&mut self) -> Result<(), NetError> {
        if self.state >= ConnectionState::Connected {
            let _ = self.queue_reliable_command("disconnect");
            let _ = self.send_packet(false);
        }
        self.reset_session();
        Ok(())
    }

    /// Queue a reliable client command (`clc_clientCommand`) such as `"team b"`, `"say hi"`,
    /// `"cp ..."`, or `"nextdl 0"`.
    pub fn queue_reliable_command(&mut self, command: impl Into<String>) -> Result<i32, NetError> {
        let unacked = self.reliable_sequence - self.reliable_acknowledge;
        if unacked >= MAX_RELIABLE_COMMANDS as i32 {
            return Err(NetError::ReliableOverflow(MAX_RELIABLE_COMMANDS));
        }
        self.reliable_sequence += 1;
        let idx = (self.reliable_sequence as usize) & (MAX_RELIABLE_COMMANDS - 1);
        self.reliable_commands[idx] = command.into();
        Ok(self.reliable_sequence)
    }

    /// Queue the `cp <server_id> <pure_checksums>` command computed from a [`PureState`].
    pub fn send_cp_command(&mut self, pure_state: &PureState) -> Result<i32, NetError> {
        let cp = pure_state.build_cp_command(self.server_id);
        self.queue_reliable_command(cp)
    }

    /// Queue the `cp <server_id> <pure_checksums>` command computed from a [`Vfs`].
    pub fn send_cp_from_vfs(&mut self, vfs: &Vfs) -> Result<i32, NetError> {
        let cp = vfs.build_cp_command(self.server_id);
        self.queue_reliable_command(cp)
    }

    /// Push a newly generated frame [`UserCmd`] into the `CMD_BACKUP` ring buffer.
    pub fn push_usercmd(&mut self, cmd: UserCmd) -> i32 {
        self.cmd_number += 1;
        let idx = (self.cmd_number as usize) & CMD_MASK;
        self.usercmds[idx] = cmd;
        self.cmd_number
    }

    /// Build a complete XOR-encoded client message payload (`CL_WritePacket` + `CL_Netchan_Encode`),
    /// ready to be framed by [`Netchan::transmit_all`].
    pub fn build_client_packet(&mut self, force_no_delta: bool) -> Result<Vec<u8>, NetError> {
        let netchan = self
            .netchan
            .as_ref()
            .ok_or(NetError::InvalidState("netchan not initialized"))?;

        let mut writer = MsgWriter::new(MAX_MSGLEN);
        writer.set_bitstream();
        writer.set_strip_high_ascii(self.config.profile.strip_high_ascii());

        // Fixed 3-long header (bytes 0..12 remain unscrambled per CL_ENCODE_START = 12).
        writer.write_long(self.server_id)?;
        writer.write_long(self.server_message_sequence)?;
        writer.write_long(self.server_command_sequence)?;

        // Write all unacknowledged reliable client commands.
        for seq in (self.reliable_acknowledge + 1)..=self.reliable_sequence {
            let cmd = &self.reliable_commands[(seq as usize) & (MAX_RELIABLE_COMMANDS - 1)];
            writer.write_byte(ClcOp::ClientCommand as u8)?;
            writer.write_long(seq)?;
            writer.write_string(cmd)?;
        }

        // Bundle redundant usercmds (`cl_packetdup + 1` frames back, up to MAX_PACKET_USERCMDS).
        let packet_dup = self.config.packet_dup.min(5) as i32;
        let old_packet_idx = ((netchan.outgoing_sequence - 1 - packet_dup) as usize) & PACKET_MASK;
        let mut count = self.cmd_number - self.out_packets[old_packet_idx].cmd_number;
        if count > MAX_PACKET_USERCMDS as i32 {
            count = MAX_PACKET_USERCMDS as i32;
        }

        let mut last_cmd_server_time = 0;
        if count >= 1 {
            let need_no_delta = force_no_delta
                || self
                    .snapshot_history
                    .latest()
                    .is_none_or(|s| !s.valid || s.message_num != self.server_message_sequence);

            writer.write_byte(if need_no_delta {
                ClcOp::MoveNoDelta as u8
            } else {
                ClcOp::Move as u8
            })?;
            writer.write_byte(count as u8)?;

            let last_server_cmd = &self.server_commands
                [(self.server_command_sequence as usize) & (MAX_RELIABLE_COMMANDS - 1)];
            let mut key = self.checksum_feed;
            key ^= self.server_message_sequence;
            key ^= msg_hash_key(last_server_cmd, 32, false);

            let mut prev = UserCmd::default();
            for i in 0..count {
                let idx = ((self.cmd_number - count + i + 1) as usize) & CMD_MASK;
                let cmd = self.usercmds[idx];
                write_delta_usercmd_key(&mut writer, key, &prev, &cmd)?;
                prev = cmd;
            }
            last_cmd_server_time = prev.server_time;
        }

        writer.write_byte(ClcOp::Eof as u8)?;
        let mut payload = writer.into_bytes();

        // Record outgoing packet metadata before Netchan increments outgoing_sequence.
        let out_idx = (netchan.outgoing_sequence as usize) & PACKET_MASK;
        self.out_packets[out_idx] = OutPacket {
            cmd_number: self.cmd_number,
            server_time: last_cmd_server_time,
            sent_at: Some(Instant::now()),
        };

        // Scramble payload starting at byte 12 (`CL_Netchan_Encode`).
        let server_cmds = &self.server_commands;
        netchan_encode_from_header(&mut payload, self.challenge, |rel_ack| {
            server_cmds[(rel_ack as usize) & (MAX_RELIABLE_COMMANDS - 1)].as_str()
        })?;

        Ok(payload)
    }

    /// Build, scramble, frame via Netchan, and transmit a client packet to the server.
    pub fn send_packet(&mut self, force_no_delta: bool) -> Result<(), NetError> {
        let server_addr = self
            .server_addr
            .ok_or(NetError::InvalidState("not connected to a server"))?;
        let payload = self.build_client_packet(force_no_delta)?;
        let datagrams = {
            let netchan = self
                .netchan
                .as_mut()
                .ok_or(NetError::InvalidState("netchan not initialized"))?;
            netchan.transmit_all(&payload)?
        };
        for dgram in datagrams {
            self.transport.send_to(&dgram, server_addr)?;
        }
        self.last_packet_sent = Instant::now();
        Ok(())
    }

    /// Poll the non-blocking UDP socket, drive handshake retransmits and state transitions, and
    /// return all decoded [`ClientEvent`]s.
    pub fn poll(&mut self) -> Result<Vec<ClientEvent>, NetError> {
        let mut events = Vec::new();

        // Handle handshake OOB retransmissions.
        if matches!(
            self.state,
            ConnectionState::Challenging | ConnectionState::Connecting
        ) && self.last_handshake_send.elapsed() >= self.config.retransmit_interval
        {
            match self.state {
                ConnectionState::Challenging => self.send_getchallenge()?,
                ConnectionState::Connecting => self.send_connect()?,
                _ => {}
            }
        }

        // Drain all queued UDP datagrams without blocking.
        loop {
            let mut buf = std::mem::take(&mut self.recv_buf);
            let recv_result = self.transport.try_recv_from(&mut buf);
            match recv_result {
                Ok(Some((len, from))) => {
                    let process_res = self.handle_datagram(from, &buf[..len], &mut events);
                    self.recv_buf = buf;
                    process_res?;
                }
                Ok(None) => {
                    self.recv_buf = buf;
                    break;
                }
                Err(err) => {
                    self.recv_buf = buf;
                    return Err(err);
                }
            }
        }

        Ok(events)
    }

    /// Query a master server with `getservers 84 full empty` and wait up to `timeout` for a
    /// response.
    pub fn query_master(
        &self,
        master_addr: SocketAddr,
        timeout: Duration,
    ) -> Result<Vec<SocketAddr>, NetError> {
        let query = build_getservers_84();
        self.transport.send_to(&query, master_addr)?;
        let mut buf = vec![0u8; MAX_MSGLEN];
        let deadline = Instant::now() + timeout;
        let mut all_servers = Vec::new();
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Some((len, _)) = self
                .transport
                .recv_with_timeout(&mut buf, remaining.min(Duration::from_millis(50)))?
            else {
                if !all_servers.is_empty() {
                    break;
                }
                continue;
            };
            if let Ok(mut batch) = parse_getservers_response(&buf[..len]) {
                all_servers.append(&mut batch);
            }
        }
        Ok(all_servers)
    }

    /// Send an OOB `getstatus` query to `server_addr` and wait up to `timeout` for a
    /// [`ServerStatus`] reply.
    pub fn query_server_status(
        &self,
        server_addr: SocketAddr,
        timeout: Duration,
    ) -> Result<Option<ServerStatus>, NetError> {
        let start = Instant::now();
        self.transport
            .send_to(&build_getstatus(None), server_addr)?;
        let mut buf = vec![0u8; MAX_MSGLEN];
        let deadline = start + timeout;
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Some((len, from)) = self.transport.recv_with_timeout(&mut buf, remaining)? else {
                return Ok(None);
            };
            if from == server_addr
                && let Ok(status) =
                    parse_status_response(&buf[..len], from, start.elapsed().as_millis() as u32)
            {
                return Ok(Some(status));
            }
        }
        Ok(None)
    }

    /// Send an OOB `getinfo` query to `server_addr` and wait up to `timeout` for a [`ServerInfo`]
    /// reply.
    pub fn query_server_info(
        &self,
        server_addr: SocketAddr,
        challenge: Option<&str>,
        timeout: Duration,
    ) -> Result<Option<ServerInfo>, NetError> {
        let start = Instant::now();
        self.transport
            .send_to(&build_getinfo(challenge), server_addr)?;
        let mut buf = vec![0u8; MAX_MSGLEN];
        let deadline = start + timeout;
        while Instant::now() < deadline {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let Some((len, from)) = self.transport.recv_with_timeout(&mut buf, remaining)? else {
                return Ok(None);
            };
            if from == server_addr
                && let Ok(info) =
                    parse_info_response(&buf[..len], from, start.elapsed().as_millis() as u32)
            {
                return Ok(Some(info));
            }
        }
        Ok(None)
    }

    fn handle_datagram(
        &mut self,
        from: SocketAddr,
        datagram: &[u8],
        events: &mut Vec<ClientEvent>,
    ) -> Result<(), NetError> {
        if is_oob_packet(datagram) {
            return self.handle_oob(from, datagram, events);
        }

        if self.state < ConnectionState::Connected {
            trace!("ignoring sequenced packet while in state {:?}", self.state);
            return Ok(());
        }

        if self.server_addr != Some(from) {
            trace!("ignoring sequenced packet from unexpected peer {from}");
            return Ok(());
        }

        self.last_packet_recv = Instant::now();

        let packet = {
            let Some(netchan) = self.netchan.as_mut() else {
                return Ok(());
            };
            match netchan.process(datagram)? {
                Some(pkt) => pkt,
                None => return Ok(()),
            }
        };

        let mut payload = packet.payload;
        let strip_high_ascii = self.config.profile.strip_high_ascii();
        let reliable_cmds = &self.reliable_commands;
        let _header_rel_ack = netchan_decode_from_header(
            &mut payload,
            self.challenge,
            packet.sequence,
            strip_high_ascii,
            |rel_ack| reliable_cmds[(rel_ack as usize) & (MAX_RELIABLE_COMMANDS - 1)].as_str(),
        )?;

        self.server_message_sequence = packet.sequence;

        let mut reader = MsgReader::new(&payload);
        let parsed = parse_server_message(
            &mut reader,
            packet.sequence,
            &mut self.server_command_sequence,
            &mut self.snapshot_history,
            self.config.profile,
        )?;

        self.reliable_acknowledge = parsed.reliable_acknowledge;
        if self.reliable_acknowledge < self.reliable_sequence - MAX_RELIABLE_COMMANDS as i32 {
            self.reliable_acknowledge = self.reliable_sequence;
        }

        for ev in parsed.events {
            match ev {
                ServerEvent::Gamestate(gs) => {
                    self.server_id = gs.server_id();
                    self.client_num = gs.client_num;
                    self.checksum_feed = gs.checksum_feed;
                    self.server_command_sequence = gs.server_command_sequence;
                    self.server_command_filter.reset(gs.server_command_sequence);
                    self.latest_gamestate = Some(gs.clone());

                    debug!(
                        server_id = self.server_id,
                        client_num = self.client_num,
                        configstrings = gs.configstrings.len(),
                        baselines = gs.baselines.len(),
                        "received svc_gamestate"
                    );

                    self.transition(ConnectionState::Primed, events);
                    events.push(ClientEvent::Gamestate(gs));

                    if self.config.auto_send_cp {
                        let cp = format!("cp {} @ {}", self.server_id, self.checksum_feed);
                        let _ = self.queue_reliable_command(cp);
                        let _ = self.send_packet(true);
                    }
                }
                ServerEvent::ServerCommand { sequence, command } => {
                    let idx = (sequence as usize) & (MAX_RELIABLE_COMMANDS - 1);
                    self.server_commands[idx] = command.clone();

                    if !self.execute_server_command(sequence, &command, events) {
                        // Connection dropped; ignore the rest of this message.
                        return Ok(());
                    }
                }
                ServerEvent::Download(dl) => {
                    events.push(ClientEvent::Download(dl));
                }
                ServerEvent::Snapshot(snap) => {
                    if snap.valid && self.state == ConnectionState::Primed {
                        self.transition(ConnectionState::Active, events);
                    }
                    events.push(ClientEvent::Snapshot(snap));
                }
            }
        }

        Ok(())
    }

    fn handle_oob(
        &mut self,
        from: SocketAddr,
        datagram: &[u8],
        events: &mut Vec<ClientEvent>,
    ) -> Result<(), NetError> {
        let ping_ms = self.last_handshake_send.elapsed().as_millis() as u32;
        let pkt = parse_oob_packet(datagram, from, ping_ms)?;

        match pkt {
            OobPacket::ChallengeResponse(ch) => {
                if self.state == ConnectionState::Challenging {
                    self.challenge = ch.challenge;
                    self.only_visible_clients = ch.only_visible_clients;
                    self.server_addr = Some(from);
                    self.last_packet_recv = Instant::now();
                    events.push(ClientEvent::ChallengeReceived(ch));
                    self.transition(ConnectionState::Connecting, events);
                    self.send_connect()?;
                } else {
                    events.push(ClientEvent::Oob(OobPacket::ChallengeResponse(ch)));
                }
            }
            OobPacket::ConnectResponse => {
                if self.state == ConnectionState::Connecting && self.server_addr == Some(from) {
                    self.netchan = Some(Netchan::new_client(self.config.qport));
                    self.last_packet_recv = Instant::now();
                    self.transition(ConnectionState::Connected, events);
                    // Send initial packet immediately so server responds with svc_gamestate.
                    self.send_packet(true)?;
                } else {
                    events.push(ClientEvent::Oob(OobPacket::ConnectResponse));
                }
            }
            OobPacket::Disconnect(reason) => {
                if self.server_addr == Some(from) && self.state != ConnectionState::Disconnected {
                    warn!(?reason, "received OOB disconnect from server");
                    self.reset_session();
                    events.push(ClientEvent::Disconnected(reason));
                } else {
                    events.push(ClientEvent::Oob(OobPacket::Disconnect(reason)));
                }
            }
            other => {
                events.push(ClientEvent::Oob(other));
            }
        }
        Ok(())
    }

    /// Run engine-side server command handling (`CL_GetServerCommand`) and emit the resulting
    /// events. Returns `false` when the connection was dropped.
    fn execute_server_command(
        &mut self,
        sequence: i32,
        command: &str,
        events: &mut Vec<ClientEvent>,
    ) -> bool {
        match self.server_command_filter.process(sequence, command) {
            ServerCommandAction::Ignore => {}
            ServerCommandAction::Forward { command } => {
                events.push(ClientEvent::ServerCommand { sequence, command });
            }
            ServerCommandAction::Configstring {
                index,
                value,
                command,
            } => {
                if let Some(gs) = &mut self.latest_gamestate {
                    gs.configstrings.insert(index, value);
                    if index == 1 {
                        self.server_id = gs.server_id();
                    }
                }
                events.push(ClientEvent::ServerCommand { sequence, command });
            }
            ServerCommandAction::MapRestart { command } => {
                // Clear outgoing commands before passing the restart to the cgame. The command
                // number is kept, as in the C client (`Com_Memset(cl.cmds, 0, ...)`).
                for cmd in &mut self.usercmds {
                    *cmd = UserCmd::default();
                }
                events.push(ClientEvent::ServerCommand { sequence, command });
            }
            ServerCommandAction::Disconnect(reason) => {
                warn!(?reason, "server sent reliable disconnect command");
                self.reset_session();
                events.push(ClientEvent::Disconnected(reason));
                return false;
            }
            ServerCommandAction::Drop(reason) => {
                warn!(%reason, "dropping connection");
                self.reset_session();
                events.push(ClientEvent::Disconnected(Some(reason)));
                return false;
            }
        }
        true
    }

    fn send_getchallenge(&mut self) -> Result<(), NetError> {
        let addr = self
            .server_addr
            .ok_or(NetError::InvalidState("missing server_addr"))?;
        let pkt = build_getchallenge();
        self.transport.send_to(&pkt, addr)?;
        self.last_handshake_send = Instant::now();
        Ok(())
    }

    fn send_connect(&mut self) -> Result<(), NetError> {
        let addr = self
            .server_addr
            .ok_or(NetError::InvalidState("missing server_addr"))?;

        let mut userinfo = self.config.userinfo.clone();
        userinfo.set(
            "protocol",
            &self.config.profile.protocol_version().to_string(),
        )?;
        userinfo.set("qport", &self.config.qport.to_string())?;
        userinfo.set("challenge", &self.challenge.to_string())?;

        let pkt = build_connect_packet(&userinfo);
        self.transport.send_to(&pkt, addr)?;
        self.last_handshake_send = Instant::now();
        Ok(())
    }

    fn transition(&mut self, next: ConnectionState, events: &mut Vec<ClientEvent>) {
        if self.state != next {
            let from = self.state;
            self.state = next;
            events.push(ClientEvent::StateChanged { from, to: next });
        }
    }

    fn reset_session(&mut self) {
        self.state = ConnectionState::Disconnected;
        self.server_addr = None;
        self.netchan = None;
        self.challenge = 0;
        self.only_visible_clients = false;
        self.server_id = 0;
        self.client_num = -1;
        self.checksum_feed = 0;
        self.server_message_sequence = 0;
        self.server_command_sequence = 0;
        for s in &mut self.server_commands {
            s.clear();
        }
        self.server_command_filter.reset(0);
        self.reliable_sequence = 0;
        self.reliable_acknowledge = 0;
        for s in &mut self.reliable_commands {
            s.clear();
        }
        self.snapshot_history.clear();
        self.latest_gamestate = None;
        for cmd in &mut self.usercmds {
            *cmd = UserCmd::default();
        }
        self.cmd_number = 0;
        for pkt in &mut self.out_packets {
            *pkt = OutPacket::default();
        }
    }
}

/// Helper to build a single client `clc_move` / `clc_moveNoDelta` message slice without a socket
/// (useful for deterministic unit tests and offline tools).
#[allow(clippy::too_many_arguments)]
pub fn build_move_message(
    server_id: i32,
    message_acknowledge: i32,
    server_command_sequence: i32,
    checksum_feed: i32,
    last_server_command: &str,
    reliable_commands: &[(i32, &str)],
    usercmds: &[UserCmd],
    no_delta: bool,
    profile: ProtocolProfile,
) -> Result<Vec<u8>, NetError> {
    let mut writer = MsgWriter::new(MAX_MSGLEN);
    writer.set_bitstream();
    writer.set_strip_high_ascii(profile.strip_high_ascii());

    writer.write_long(server_id)?;
    writer.write_long(message_acknowledge)?;
    writer.write_long(server_command_sequence)?;

    for &(seq, cmd) in reliable_commands {
        writer.write_byte(ClcOp::ClientCommand as u8)?;
        writer.write_long(seq)?;
        writer.write_string(cmd)?;
    }

    if !usercmds.is_empty() {
        let count = usercmds.len().min(MAX_PACKET_USERCMDS);
        writer.write_byte(if no_delta {
            ClcOp::MoveNoDelta as u8
        } else {
            ClcOp::Move as u8
        })?;
        writer.write_byte(count as u8)?;

        let key =
            checksum_feed ^ message_acknowledge ^ msg_hash_key(last_server_command, 32, false);
        let mut prev = UserCmd::default();
        for &cmd in &usercmds[..count] {
            write_delta_usercmd_key(&mut writer, key, &prev, &cmd)?;
            prev = cmd;
        }
    }

    writer.write_byte(ClcOp::Eof as u8)?;
    Ok(writer.into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_client() -> NetClient {
        NetClient::bind_ephemeral(NetClientConfig::default()).expect("bind ephemeral UDP socket")
    }

    #[test]
    fn bcs_sequence_yields_single_configstring_update() {
        let mut client = test_client();
        client.latest_gamestate = Some(Gamestate::default());
        let mut events = Vec::new();
        assert!(client.execute_server_command(1, r#"bcs0 0 "\mapname\oasis""#, &mut events));
        assert!(client.execute_server_command(2, r#"bcs1 0 "\sv_hostname\Big""#, &mut events));
        assert!(client.execute_server_command(3, r#"bcs2 0 " Server""#, &mut events));

        assert_eq!(events.len(), 1);
        let ClientEvent::ServerCommand { sequence, command } = &events[0] else {
            panic!("expected a single ServerCommand event, got {events:?}");
        };
        assert_eq!(*sequence, 3);
        assert_eq!(command, r#"cs 0 "\mapname\oasis\sv_hostname\Big Server""#);
        assert_eq!(
            client
                .gamestate()
                .and_then(|gs| gs.configstrings.get(&0))
                .map(String::as_str),
            Some(r"\mapname\oasis\sv_hostname\Big Server")
        );
    }

    #[test]
    fn map_restart_clears_queued_usercmds_but_keeps_cmd_number() {
        let mut client = test_client();
        for t in 1..=5 {
            client.push_usercmd(UserCmd {
                server_time: t * 50,
                ..UserCmd::default()
            });
        }
        let mut events = Vec::new();
        assert!(client.execute_server_command(1, "map_restart 0", &mut events));
        assert_eq!(client.cmd_number, 5);
        assert!(client.usercmds.iter().all(|c| *c == UserCmd::default()));
        assert!(matches!(
            &events[..],
            [ClientEvent::ServerCommand { command, .. }] if command == "map_restart 0"
        ));
    }

    #[test]
    fn comment_commands_are_not_forwarded() {
        let mut client = test_client();
        let mut events = Vec::new();
        assert!(client.execute_server_command(1, "//auth-srv challenge 123", &mut events));
        assert!(events.is_empty());
    }

    #[test]
    fn cycled_out_reliable_command_drops_connection() {
        let mut client = test_client();
        let mut events = Vec::new();
        assert!(client.execute_server_command(1, "print \"a\"", &mut events));
        let lost = 2 + MAX_RELIABLE_COMMANDS as i32;
        assert!(!client.execute_server_command(lost, "print \"b\"", &mut events));
        assert!(matches!(
            events.last(),
            Some(ClientEvent::Disconnected(Some(reason)))
                if reason == crate::server_cmd::ERR_RELIABLE_CYCLED_OUT
        ));
        assert_eq!(client.state(), ConnectionState::Disconnected);
    }
}
