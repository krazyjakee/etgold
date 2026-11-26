//! High-level Protocol 84 / ET:Legacy `NetClient` state machine, reliable command queue, and
//! redundant `clc_move` / `usercmd_t` packet builder (`client/cl_main.c`, `client/cl_input.c`).
//!
//! Connection lifecycle (issue #51): `getchallenge` → `getinfo <challenge>` (user agent →
//! [`ProtocolProfile`] auto-detection) → `connect`, `cl_timeout`, Connection Interrupted, OOB
//! `disconnect` anti-spoof, `[err_*]` / `et://` prints, `reconnect`, `rcon`, `serverstatus`,
//! `ping`, `echo`. Server clock sync (issue #50) lives in [`ServerClock`].

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use etgold_cvar::{CmdArgs, CvarRegistry, InfoString};
use etgold_vfs::{PureState, Vfs};
use serde::{Deserialize, Serialize};
use tracing::{debug, trace, warn};

use crate::address::{AddressFamily, ServerTarget, resolve_server_address, unspecified_bind_for};
use crate::agent::UserAgent;
use crate::clock::{
    ClockFrame, SNAPFLAG_NOT_ACTIVE, SNAPFLAG_RATE_DELAYED, ServerClock, ServerClockConfig,
};
use crate::cvars::random_qport;
use crate::demo::{DemoRecorder, DemoStatus};
use crate::error::NetError;
use crate::msg::{MAX_MSGLEN, MsgReader, MsgWriter, msg_hash_key};
use crate::netchan::{
    MAX_PACKETLEN, Netchan, netchan_decode_from_header, netchan_encode_from_header,
};
use crate::netsim::{PacketSimulator, SimVerdict};
use crate::oob::{
    ChallengeResponse, OobPacket, ServerInfo, ServerPrint, ServerStatus, build_connect_packet,
    build_getchallenge, build_getinfo, build_getservers_84, build_getstatus, build_oob_print,
    build_rcon, is_oob_packet, parse_getservers_response, parse_info_response, parse_oob_packet,
    parse_status_response,
};
use crate::protocol::{
    CMD_BACKUP, CMD_MASK, ClcOp, MAX_PACKET_USERCMDS, MAX_RELIABLE_COMMANDS, PACKET_BACKUP,
    PACKET_MASK, PROTOCOL_VERSION, ProtocolProfile, UserCmd, write_delta_usercmd_key,
};
use crate::server_cmd::{ServerCommandAction, ServerCommandFilter};
use crate::snapshot::{
    DownloadMessage, Gamestate, SharedServerEvent, Snapshot, SnapshotHistory,
    parse_server_message_shared,
};
use crate::transport::{UdpTransport, UdpTransportConfig};

/// Default handshake retransmit interval matching id Tech 3 `RETRANSMIT_TIMEOUT` (3 seconds).
pub const DEFAULT_RETRANSMIT_INTERVAL: Duration = Duration::from_secs(3);
/// Default `cl_timeout` (200 seconds).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(200);
/// OOB `disconnect` packets are ignored if a sequenced packet arrived within this window
/// (`CL_DisconnectPacket` anti-spoof guard).
pub const DISCONNECT_SPOOF_WINDOW: Duration = Duration::from_secs(3);
/// `CL_Disconnect` writes the packet carrying the reliable `disconnect` this many times.
pub const DISCONNECT_PACKET_COUNT: usize = 3;
/// Consecutive over-timeout frames before dropping (`cl.timeoutcount > 5`).
pub const TIMEOUT_FRAME_COUNT: u32 = 5;
/// Reason reported when `cl_timeout` expires.
pub const TIMEOUT_MESSAGE: &str = "Server connection timed out.";
/// Reason reported for a reason-less OOB `disconnect`.
pub const UNKNOWN_DISCONNECT_MESSAGE: &str = "Server disconnected for unknown reason";
/// Number of per-snapshot lagometer samples retained.
pub const SNAPSHOT_STATS_CAPACITY: usize = 128;
/// Ping value used when no matching outgoing packet exists (`cl.snap.ping = 999`).
pub const UNKNOWN_PING: i32 = 999;
/// Outstanding `ping` / `serverstatus` requests are forgotten after this long.
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_PENDING_QUERIES: usize = 32;
/// Upper bound on datagrams drained per [`NetClient::poll`] so a UDP flood cannot starve the
/// caller's frame (matches the `BrowserService::poll` budget).
pub const MAX_DATAGRAMS_PER_POLL: usize = 1024;

/// Client connection lifecycle state (`connstate_t`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum ConnectionState {
    /// No active server connection (`CA_DISCONNECTED`).
    Disconnected,
    /// Sent `getchallenge`, awaiting `challengeResponse` (`CA_CONNECTING`).
    Challenging,
    /// Challenge received; querying `getinfo` (`CA_CHALLENGING_INFO`) and then sending the
    /// Huffman-compressed `connect`, awaiting `connectResponse` (`CA_CHALLENGING`).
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
    /// Target Protocol 84 dialect (`Et260b` or `EtLegacy`). Overwritten by the `getinfo` user
    /// agent when [`Self::detect_profile`] is set.
    pub profile: ProtocolProfile,
    /// Base client userinfo (`name`, `rate`, `snaps`, `cl_guid`, etc.). Build it from the cvar
    /// registry with [`NetClientConfig::from_cvars`].
    pub userinfo: InfoString,
    /// Client Netchan `qport` (`net_qport`, random per process by default).
    pub qport: u16,
    /// Redundant `usercmd_t` packet duplication count (`cl_packetdup`, clamped `0..=5`).
    pub packet_dup: usize,
    /// Handshake OOB retransmit interval (`getchallenge` / `getinfo` / `connect`).
    pub retransmit_interval: Duration,
    /// Automatically queue `"cp <server_id>"` upon receiving `svc_gamestate` (set to `false` when
    /// supplying `sv_pure 1` pak checksums via [`NetClient::send_cp_from_vfs`]).
    pub auto_send_cp: bool,
    /// Query `getinfo` after the challenge and pick [`Self::profile`] from the server's `version`
    /// user agent (`CA_CHALLENGING_INFO`).
    pub detect_profile: bool,
    /// Drop the connection after this long without a server packet (`cl_timeout`).
    pub timeout: Duration,
    /// Simulated outgoing packet loss percentage (`cl_packetloss`).
    pub packet_loss: u32,
    /// Simulated outgoing packet delay (`cl_packetdelay`).
    pub packet_delay: Duration,
    /// Server clock tunables (`cl_timeNudge`, `cl_extrapolationMargin`, `cl_showTimeDelta`).
    pub clock: ServerClockConfig,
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
        let _ = userinfo.set("cg_uinfo", "13 0 30");
        // Like an ET:Legacy client without a stored etkey: derive the GUID from a freshly
        // generated key so `g_guidCheck` servers accept the connection. The game client
        // replaces this with the persisted `etkey` GUID via `NetClientConfig::from_cvars`.
        if let Some(guid) = crate::etkey::guid_from_etkey(crate::etkey::generate_etkey().as_bytes())
        {
            let _ = userinfo.set("cl_guid", &guid);
        }

        Self {
            profile: ProtocolProfile::EtLegacy,
            userinfo,
            qport: random_qport(),
            packet_dup: 1,
            retransmit_interval: DEFAULT_RETRANSMIT_INTERVAL,
            auto_send_cp: true,
            detect_profile: true,
            timeout: DEFAULT_TIMEOUT,
            packet_loss: 0,
            packet_delay: Duration::ZERO,
            clock: ServerClockConfig::default(),
            transport: UdpTransportConfig::default(),
        }
    }
}

impl NetClientConfig {
    /// Returns `true` if HTTP autodownloads (`cl_wwwDownload`) are enabled in [`Self::userinfo`].
    #[must_use]
    pub fn www_download_enabled(&self) -> bool {
        self.userinfo
            .get("cl_wwwDownload")
            .is_none_or(|v| v.trim().parse::<i32>().unwrap_or(1) != 0)
    }

    /// Updates `cl_wwwDownload` in [`Self::userinfo`] (`"1"` when enabled, `"0"` when disabled).
    pub fn set_www_download(&mut self, enabled: bool) {
        let _ = self
            .userinfo
            .set("cl_wwwDownload", if enabled { "1" } else { "0" });
    }

    /// Propagates the `cl_wwwDownload` cvar from `cvars` into [`Self::userinfo`] even if the cvar
    /// was registered without `CvarFlags::USERINFO`, overriding the `"1"` default when set to `0`.
    pub fn sync_www_download_from_cvars(&mut self, cvars: &CvarRegistry) {
        if let Some(enabled) = cvars.get_i32("cl_wwwDownload").map(|v| v != 0) {
            self.set_www_download(enabled);
        }
    }
}

/// Per-snapshot network statistics for the lagometer / netgraph (`CL_ParseSnapshot`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotStats {
    /// Netchan sequence carrying the snapshot.
    pub message_num: i32,
    /// Server time of the snapshot.
    pub server_time: i32,
    /// Round trip in ms (`cl.snap.ping`, [`UNKNOWN_PING`] if no matching usercmd packet).
    pub ping_ms: i32,
    /// Raw `SNAPFLAG_*` bits.
    pub snap_flags: u8,
    /// Server held this snapshot back because of `rate` (`SNAPFLAG_RATE_DELAYED`).
    pub rate_delayed: bool,
    /// Server packets missing between the previous snapshot and this one.
    pub dropped_packets: i32,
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
    /// The `getinfo` step identified the server engine and selected a wire dialect.
    ProfileDetected {
        /// Selected dialect.
        profile: ProtocolProfile,
        /// Parsed server user agent.
        agent: UserAgent,
    },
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
    /// OOB `print` from the server or the `rcon` target (rcon replies, informational text).
    Print {
        /// Sender.
        from: SocketAddr,
        /// Message body.
        message: String,
    },
    /// The server redirected us via an `et://` print; the connection was dropped.
    Redirect(String),
    /// Non-handshake or informational OOB packet received (`infoResponse` / `statusResponse`
    /// carry the measured ping for `ping` / `serverstatus` requests).
    Oob(OobPacket),
    /// Connection ended: server drop, `[err_*]` rejection, plain handshake rejection such as
    /// `Server is full.`, protocol mismatch, or `cl_timeout`. Carries the user-facing reason.
    Disconnected(Option<String>),
}

/// `challengeResponse` from an address other than the dialled one, awaiting confirmation
/// (#245).
#[derive(Debug, Clone)]
struct PendingHandoff {
    /// Address that answered instead of the dialled server.
    addr: SocketAddr,
    /// Its challenge, adopted once the hand-off is confirmed.
    response: ChallengeResponse,
    /// Random `getinfo` argument the address must echo back (`SVC_Info` `challenge` key).
    nonce: String,
    /// When the `getinfo` probe was sent.
    probed_at: Instant,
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

    /// Last server string passed to connect (`cls.servername`), kept for `reconnect`.
    server_name: Option<String>,
    /// Last rejection / drop reason (`clc.serverMessage` / `com_errorMessage`).
    server_message: Option<String>,
    /// Waiting for the handshake `infoResponse` (`CA_CHALLENGING_INFO`).
    awaiting_info: bool,
    /// Server engine identified during the handshake (`clc.agent`).
    server_agent: Option<UserAgent>,
    /// Consecutive frames past `cl_timeout` (`cl.timeoutcount`).
    timeout_count: u32,
    /// Target of the last `rcon` command (`rcon_address`).
    rcon_addr: Option<SocketAddr>,
    /// Outstanding `ping` / `serverstatus` requests.
    pending_queries: Vec<(SocketAddr, Instant)>,

    challenge: i32,
    only_visible_clients: bool,
    /// Unconfirmed `challengeResponse` hand-off (see [`Self::probe_challenge_handoff`]).
    pending_handoff: Option<PendingHandoff>,
    /// Last HTTP redirect URL declined with `wwwdl fail` while `cl_wwwDownload` is 0, so a
    /// repeated redirect for the same file is not declined twice.
    www_declined_url: Option<String>,
    server_id: i32,
    client_num: i32,
    checksum_feed: i32,

    /// Sequence number of the last server Netchan packet processed.
    server_message_sequence: i32,
    /// Sequence number of the last reliable server command received.
    server_command_sequence: i32,
    /// Ring buffer of received server commands (`MAX_RELIABLE_COMMANDS = 256`), as the raw
    /// bytes the server keys `MSG_HashKey` / `SV_Netchan_Decode` on (#229).
    server_commands: Vec<Vec<u8>>,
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
    last_snapshot_message_num: Option<i32>,
    snapshot_stats: VecDeque<SnapshotStats>,
    clock: ServerClock,

    usercmds: Vec<UserCmd>,
    cmd_number: i32,
    out_packets: Vec<OutPacket>,

    net_sim: PacketSimulator,
    /// Active `.dm_84` recording (`clc.demo`).
    demo: Option<DemoRecorder>,
    /// `//auth-srv ...` commands (without the `//`) awaiting the auth handler.
    auth_commands: Vec<String>,
    last_handshake_send: Instant,
    last_packet_sent: Instant,
    /// Latest integer-ms client clock passed to [`Self::set_cgame_time`] (`cls.realtime`).
    frame_realtime_ms: Option<i32>,
    /// `cls.realtime` when the last packet was sent (`clc.lastPacketSentTime`), so
    /// `CL_ReadyToSendPacket` compares on the same integer-ms clock as the frame limiter.
    last_packet_realtime_ms: Option<i32>,
    last_packet_recv: Instant,
    recv_buf: Vec<u8>,
    tx_writer: MsgWriter,
    tx_dgram_buf: Vec<u8>,
    rx_payload_buf: Vec<u8>,
}

impl NetClient {
    /// Create a new disconnected [`NetClient`] bound to `bind_addr`.
    pub fn new(bind_addr: SocketAddr, config: NetClientConfig) -> Result<Self, NetError> {
        let transport = UdpTransport::bind(bind_addr, config.transport.clone())?;
        let now = Instant::now();
        let net_sim = PacketSimulator::new(config.packet_loss, config.packet_delay);
        let clock = ServerClock::new(config.clock);
        Ok(Self {
            transport,
            config,
            state: ConnectionState::Disconnected,
            server_addr: None,
            netchan: None,
            server_name: None,
            server_message: None,
            awaiting_info: false,
            server_agent: None,
            timeout_count: 0,
            rcon_addr: None,
            pending_queries: Vec::new(),
            challenge: 0,
            only_visible_clients: false,
            pending_handoff: None,
            www_declined_url: None,
            server_id: 0,
            client_num: -1,
            checksum_feed: 0,
            server_message_sequence: 0,
            server_command_sequence: 0,
            server_commands: vec![Vec::new(); MAX_RELIABLE_COMMANDS],
            server_command_filter: ServerCommandFilter::new(),
            reliable_sequence: 0,
            reliable_acknowledge: 0,
            reliable_commands: vec![String::new(); MAX_RELIABLE_COMMANDS],
            snapshot_history: SnapshotHistory::new(),
            latest_gamestate: None,
            last_snapshot_message_num: None,
            snapshot_stats: VecDeque::with_capacity(SNAPSHOT_STATS_CAPACITY),
            clock,
            usercmds: vec![UserCmd::default(); CMD_BACKUP],
            cmd_number: 0,
            out_packets: vec![OutPacket::default(); PACKET_BACKUP],
            net_sim,
            demo: None,
            auth_commands: Vec::new(),
            last_handshake_send: now,
            last_packet_sent: now,
            frame_realtime_ms: None,
            last_packet_realtime_ms: None,
            last_packet_recv: now,
            recv_buf: vec![0u8; MAX_MSGLEN],
            tx_writer: MsgWriter::new(MAX_MSGLEN),
            tx_dgram_buf: Vec::with_capacity(MAX_PACKETLEN),
            rx_payload_buf: Vec::with_capacity(MAX_MSGLEN),
        })
    }

    /// Create a new disconnected IPv4 [`NetClient`] on an ephemeral local port (`0.0.0.0:0`).
    /// The socket is transparently re-bound as IPv6 when connecting to an IPv6 server.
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

    /// Last server string passed to [`Self::connect_to`] / [`Self::connect`] (`cls.servername`).
    #[must_use]
    pub fn server_name(&self) -> Option<&str> {
        self.server_name.as_deref()
    }

    /// Last rejection / drop reason, for the connection screen (`clc.serverMessage`).
    #[must_use]
    pub fn server_message(&self) -> Option<&str> {
        self.server_message.as_deref()
    }

    /// Server engine identified by the `getinfo` handshake step, if any.
    #[must_use]
    pub fn server_agent(&self) -> Option<&UserAgent> {
        self.server_agent.as_ref()
    }

    /// `true` while still waiting for the handshake `infoResponse` (`CA_CHALLENGING_INFO`).
    #[must_use]
    pub fn awaiting_server_info(&self) -> bool {
        self.awaiting_info
    }

    /// Return the current client configuration.
    #[must_use]
    pub fn config(&self) -> &NetClientConfig {
        &self.config
    }

    /// Mutable access to client configuration (e.g. to update userinfo before [`Self::connect`]).
    /// Call [`Self::sync_config`] afterwards to apply clock / packet simulation changes.
    pub fn config_mut(&mut self) -> &mut NetClientConfig {
        &mut self.config
    }

    /// Re-apply clock tunables and packet simulation from [`Self::config`] (e.g. after the
    /// `cl_timeNudge` or `cl_packetloss` cvars changed).
    pub fn sync_config(&mut self) {
        self.clock.config = self.config.clock;
        self.net_sim
            .configure(self.config.packet_loss, self.config.packet_delay);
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

    /// Milliseconds elapsed since the last packet was sent, using the caller's integer-ms
    /// `cls.realtime` clock from [`Self::set_cgame_time`] when available so `cl_maxpackets 125`
    /// at `com_maxfps 125` (`8 ms`) never misses a frame due to `7.99 ms` wall-clock truncation.
    #[must_use]
    pub fn ms_since_last_send(&self) -> u64 {
        if let (Some(now), Some(last)) = (self.frame_realtime_ms, self.last_packet_realtime_ms) {
            return u64::from(now.wrapping_sub(last).max(0).unsigned_abs());
        }
        u64::try_from(self.last_packet_sent.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Round-trip ping of the latest snapshot in milliseconds (`cl.snap.ping`), measured when it
    /// arrived against our sent packet ring (`CL_ParseSnapshot`).
    #[must_use]
    pub fn estimated_ping_ms(&self) -> Option<u32> {
        self.snapshot_stats
            .back()
            .map(|s| s.ping_ms.max(0).unsigned_abs())
    }

    /// Statistics of the most recent snapshot.
    #[must_use]
    pub fn last_snapshot_stats(&self) -> Option<&SnapshotStats> {
        self.snapshot_stats.back()
    }

    /// Recent per-snapshot statistics, oldest first (up to [`SNAPSHOT_STATS_CAPACITY`]).
    pub fn snapshot_stats(&self) -> impl Iterator<Item = &SnapshotStats> {
        self.snapshot_stats.iter()
    }

    /// Remove and return all buffered per-snapshot statistics (lagometer feed).
    pub fn drain_snapshot_stats(&mut self) -> Vec<SnapshotStats> {
        self.snapshot_stats.drain(..).collect()
    }

    /// Borrow the server clock.
    #[must_use]
    pub fn clock(&self) -> &ServerClock {
        &self.clock
    }

    /// Mutable server clock (e.g. [`ServerClock::set_cgame_flags`] for `SHOWGAMEVIEW`).
    pub fn clock_mut(&mut self) -> &mut ServerClock {
        &mut self.clock
    }

    /// Per-frame server time update (`CL_SetCGameTime`). Call once per frame after [`Self::poll`]
    /// with the client's monotonic `realtime` and frame duration in ms. Returns `Ok(None)` until
    /// the first active snapshot. An error means the snapshot clock went backwards (ERR_DROP):
    /// disconnect.
    pub fn set_cgame_time(
        &mut self,
        realtime_ms: i32,
        frame_msec: i32,
        timescale: f32,
    ) -> Result<Option<ClockFrame>, NetError> {
        self.frame_realtime_ms = Some(realtime_ms);
        if self.state < ConnectionState::Primed {
            return Ok(None);
        }
        self.clock
            .set_cgame_time(realtime_ms, frame_msec, timescale)
            .map_err(|err| NetError::Protocol(err.to_string()))
    }

    /// `true` when the server has not acknowledged any of our last `CMD_BACKUP` usercmds
    /// (`CG_DrawDisconnect` phone-jack check). `cg_time` is the current cgame time (`cg.time`),
    /// used to ignore commands from before a `map_restart`.
    #[must_use]
    pub fn connection_interrupted(&self, cg_time: i32) -> bool {
        if self.state != ConnectionState::Active {
            return false;
        }
        let Some(snap) = self.snapshot_history.latest() else {
            return false;
        };
        let cmd_num = self.cmd_number - CMD_BACKUP as i32 + 1;
        if cmd_num <= 0 {
            return false;
        }
        let cmd = self.usercmds[(cmd_num as usize) & CMD_MASK];
        !(cmd.server_time <= snap.player_state.command_time || cmd.server_time > cg_time)
    }

    /// Initiate a Protocol 84 connection handshake to `server_addr`, re-binding the socket to the
    /// server's address family if needed.
    ///
    /// Transitions to [`ConnectionState::Challenging`] and immediately sends `getchallenge`.
    pub fn connect(&mut self, server_addr: SocketAddr) -> Result<(), NetError> {
        self.reset_session();
        self.ensure_socket_family(server_addr)?;
        self.server_addr = Some(server_addr);
        self.server_name = Some(server_addr.to_string());
        self.server_message = None;
        self.state = ConnectionState::Challenging;
        self.send_getchallenge()?;
        Ok(())
    }

    /// `connect [-4|-6] <server>`: resolve `host[:port]`, `[v6]:port` or
    /// `et://host[:port][/password]` (setting the `password` userinfo) and connect.
    pub fn connect_to(
        &mut self,
        server: &str,
        family: AddressFamily,
    ) -> Result<SocketAddr, NetError> {
        let target = ServerTarget::parse(server)?;
        let addr = target.resolve(family)?;
        if let Some(password) = &target.password {
            self.config.userinfo.set("password", password)?;
        }
        self.connect(addr)?;
        self.server_name = Some(target.server_name);
        Ok(addr)
    }

    /// `reconnect`: connect again to the last server string (`CL_Reconnect_f`).
    pub fn reconnect(&mut self) -> Result<SocketAddr, NetError> {
        let name = self
            .server_name
            .clone()
            .filter(|n| !n.is_empty() && n != "localhost")
            .ok_or_else(|| NetError::Command("Can't reconnect to localhost".to_owned()))?;
        self.connect_to(&name, AddressFamily::Any)
    }

    /// Disconnect from the current server (`CL_Disconnect`), sending a reliable `"disconnect"`
    /// command if connected. The session is reset right after, so the command is never
    /// retransmitted: like ET, the packet goes out [`DISCONNECT_PACKET_COUNT`] times in case one
    /// is dropped, or the server keeps a ghost in the slot until `sv_timeout` (#234).
    pub fn disconnect(&mut self) -> Result<(), NetError> {
        if self.state >= ConnectionState::Connected {
            let _ = self.queue_reliable_command("disconnect");
            for _ in 0..DISCONNECT_PACKET_COUNT {
                if let Err(err) = self.send_packet(false) {
                    debug!(%err, "failed to send disconnect packet");
                }
            }
        }
        self.reset_session();
        Ok(())
    }

    /// `rcon <command>` (`CL_Rcon_f`): send to the connected server, or to `rcon_address`
    /// (`rconAddress`) when not connected. Replies arrive as [`ClientEvent::Print`].
    pub fn send_rcon(
        &mut self,
        password: &str,
        command: &str,
        rcon_address: &str,
    ) -> Result<SocketAddr, NetError> {
        if password.is_empty() {
            return Err(NetError::Command(
                "You must set 'rconPassword' before issuing a rcon command".to_owned(),
            ));
        }
        let to = match self.server_addr {
            Some(addr) if self.state >= ConnectionState::Connected => addr,
            _ => {
                if rcon_address.trim().is_empty() {
                    return Err(NetError::Command(
                        "You must either be connected, or set the 'rconAddress' cvar to issue rcon commands"
                            .to_owned(),
                    ));
                }
                let addr = resolve_server_address(rcon_address, AddressFamily::Any)?;
                self.ensure_socket_family(addr)?;
                addr
            }
        };
        self.rcon_addr = Some(to);
        self.send_raw(&build_rcon(password, command), to)?;
        Ok(to)
    }

    /// `serverstatus [-4|-6] [server]` (`CL_ServerStatus_f`): send `getstatus` to `target` or, if
    /// `None`, to the active server. The reply arrives as `ClientEvent::Oob(StatusResponse)` with
    /// its ping; format it with [`ServerStatus::to_console_text`].
    pub fn send_server_status(
        &mut self,
        target: Option<&str>,
        family: AddressFamily,
    ) -> Result<SocketAddr, NetError> {
        let to = match target {
            Some(t) => {
                let addr = resolve_server_address(t, family)?;
                self.ensure_socket_family(addr)?;
                addr
            }
            None => match self.server_addr {
                Some(addr) if self.state == ConnectionState::Active => addr,
                _ => {
                    return Err(NetError::Command(
                        "Not connected to a server.\nusage: serverstatus [-4|-6] server".to_owned(),
                    ));
                }
            },
        };
        self.send_raw(&build_getstatus(None), to)?;
        self.track_query(to);
        Ok(to)
    }

    /// `ping [-4|-6] <server>` (`CL_Ping_f`): send `getinfo xxx`. The reply arrives as
    /// `ClientEvent::Oob(InfoResponse)` whose `ping_ms` is the measured round trip.
    pub fn send_ping(
        &mut self,
        target: &str,
        family: AddressFamily,
    ) -> Result<SocketAddr, NetError> {
        let to = resolve_server_address(target, family)?;
        self.ensure_socket_family(to)?;
        self.send_raw(&build_getinfo(Some("xxx")), to)?;
        self.track_query(to);
        Ok(to)
    }

    /// `clientinfo` console output (`CL_Clientinfo_f`).
    #[must_use]
    pub fn clientinfo_text(&self) -> String {
        let mut out = String::from("--------- Client Information ---------\n");
        out.push_str(&format!("state: {:?}\n", self.state));
        out.push_str(&format!(
            "Server: {}\n",
            self.server_name.as_deref().unwrap_or_default()
        ));
        out.push_str("User info settings:\n");
        for (key, value) in self.config.userinfo.iter() {
            out.push_str(&format!("{key:<20}{value}\n"));
        }
        out.push_str("--------------------------------------\n");
        out
    }

    /// `configstrings` console output (`CL_Configstrings_f`); `None` when not active
    /// ("Not connected to a server").
    #[must_use]
    pub fn configstrings_text(&self) -> Option<String> {
        if self.state != ConnectionState::Active {
            return None;
        }
        let gs = self.latest_gamestate.as_ref()?;
        Some(
            gs.configstrings
                .iter()
                .map(|(index, value)| format!("{index:4}: {value}\n"))
                .collect(),
        )
    }

    /// Configure simulated outgoing loss / delay (`cl_packetloss`, `cl_packetdelay`).
    pub fn set_packet_simulation(&mut self, loss_percent: u32, delay: Duration) {
        self.config.packet_loss = loss_percent;
        self.config.packet_delay = delay;
        self.net_sim.configure(loss_percent, delay);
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
    ///
    /// The server clock's pending drift bits (`0x2` forward / `0x4` backward) are merged into
    /// `cmd.flags` and then cleared, as `CL_FinishMove` / `CL_CreateCmd` do. Stamp
    /// `cmd.server_time` from [`ServerClock::server_time`] (or use [`ServerClock::finish_usercmd`]).
    pub fn push_usercmd(&mut self, mut cmd: UserCmd) -> i32 {
        self.clock.apply_usercmd_flags(&mut cmd);
        self.cmd_number += 1;
        let idx = (self.cmd_number as usize) & CMD_MASK;
        self.usercmds[idx] = cmd;
        self.cmd_number
    }

    /// Current usercmd number (`cl.cmdNumber`).
    #[must_use]
    pub fn cmd_number(&self) -> i32 {
        self.cmd_number
    }

    /// `cl.serverTime` for this frame's new usercmd (`CL_CreateNewCommands` /
    /// `CL_FinishMove`), or `None` before the gamestate (`< CA_PRIMED`: no usercmds yet).
    ///
    /// Once the clock runs this is [`ServerClock::server_time`]. While primed and still
    /// inactive it is the latest snapshot's time (vanilla sends `SNAPFLAG_NOT_ACTIVE`
    /// snapshots), or `0` without one: ET:Legacy sends a primed client no snapshot at all and
    /// only puts it into the world when its first usercmd arrives (`SV_UserMove`), so usercmds
    /// must flow before the clock starts or the join hangs (#225).
    #[must_use]
    pub fn usercmd_server_time(&self) -> Option<i32> {
        if self.state < ConnectionState::Primed {
            return None;
        }
        if self.clock.is_active() {
            return Some(self.clock.server_time());
        }
        Some(
            self.snapshot_history
                .latest()
                .map_or(0, |snap| snap.server_time),
        )
    }

    /// `CL_CheckUserinfo`: replaces the userinfo and, when connected and it changed, queues a
    /// reliable `userinfo "<info>"` so the server (scoreboard, name) updates without a
    /// reconnect. Returns `true` when the userinfo changed.
    pub fn update_userinfo(&mut self, info: InfoString) -> Result<bool, NetError> {
        if info == self.config.userinfo {
            return Ok(false);
        }
        let wire = (self.state >= ConnectionState::Connected).then(|| info.to_wire_string());
        self.config.userinfo = info;
        if let Some(wire) = wire {
            self.queue_reliable_command(format!("userinfo \"{wire}\""))?;
        }
        Ok(true)
    }

    /// `CL_Record`: starts recording to `path` (`<fs_game>/demos/<name>.dm_84`). The header is
    /// synthesised from the current configstrings and baselines; server messages are appended
    /// from the next uncompressed snapshot on (`clc.demo.waiting`), while usercmds are sent
    /// without delta to request one.
    pub fn start_demo_recording(&mut self, path: &Path, name: &str) -> Result<(), NetError> {
        if self.demo.is_some() {
            return Err(NetError::Command("Already recording.".to_owned()));
        }
        if self.state != ConnectionState::Active {
            return Err(NetError::Command(
                "You must be in a level to record.".to_owned(),
            ));
        }
        let mut gs = self
            .latest_gamestate
            .clone()
            .ok_or(NetError::InvalidState("no gamestate"))?;
        gs.server_command_sequence = self.server_command_sequence;
        gs.client_num = self.client_num;
        gs.checksum_feed = self.checksum_feed;
        self.demo = Some(DemoRecorder::create(
            path,
            name,
            &gs,
            self.reliable_sequence,
            self.server_message_sequence,
            self.config.profile,
        )?);
        Ok(())
    }

    /// `CL_StopRecord_f`: writes the end marker and closes the file. Returns the finished
    /// recording, or `None` when not recording.
    pub fn stop_demo_recording(&mut self) -> Result<Option<DemoStatus>, NetError> {
        let Some(demo) = self.demo.take() else {
            return Ok(None);
        };
        let status = demo.status();
        demo.writer.finish()?;
        Ok(Some(status))
    }

    /// Active recording (`cl_demorecording`, `cl_demofilename`, `cl_demooffset`).
    #[must_use]
    pub fn demo_status(&self) -> Option<DemoStatus> {
        self.demo.as_ref().map(DemoRecorder::status)
    }

    /// Drains received `//auth-srv` commands (text after `//`, e.g. `auth-srv challenge abc`).
    pub fn take_auth_commands(&mut self) -> Vec<String> {
        std::mem::take(&mut self.auth_commands)
    }

    /// Saves one parsed server message to the active demo. While waiting for the first
    /// uncompressed snapshot only a new gamestate (map change) is saved: it is a complete
    /// resync point that supersedes the header's configstrings and baselines.
    fn record_demo_message_flags(
        demo_slot: &mut Option<DemoRecorder>,
        sequence: i32,
        payload: &[u8],
        has_uncompressed_snapshot: bool,
        has_gamestate: bool,
    ) {
        let Some(demo) = demo_slot.as_mut() else {
            return;
        };
        if demo.waiting && has_uncompressed_snapshot {
            demo.waiting = false;
        }
        if demo.waiting && !has_gamestate {
            return;
        }
        if let Err(err) = demo.writer.write_message(sequence, payload) {
            warn!(%err, path = %demo.path.display(), "demo write failed; recording stopped");
            *demo_slot = None;
        }
    }

    #[cfg(test)]
    fn record_demo_message(
        &mut self,
        sequence: i32,
        payload: &[u8],
        events: &[crate::snapshot::ServerEvent],
    ) {
        let has_uncompressed_snapshot = events.iter().any(|ev| {
            matches!(
                ev,
                crate::snapshot::ServerEvent::Snapshot(snap) if snap.delta_num <= 0
            )
        });
        let has_gamestate = events
            .iter()
            .any(|ev| matches!(ev, crate::snapshot::ServerEvent::Gamestate(_)));
        Self::record_demo_message_flags(
            &mut self.demo,
            sequence,
            payload,
            has_uncompressed_snapshot,
            has_gamestate,
        );
    }

    /// Build and XOR-scramble a client message payload directly inside `self.tx_writer`.
    fn build_client_packet_in_scratch(&mut self, force_no_delta: bool) -> Result<(), NetError> {
        let outgoing_sequence = self
            .netchan
            .as_ref()
            .ok_or(NetError::InvalidState("netchan not initialized"))?
            .outgoing_sequence;

        let writer = &mut self.tx_writer;
        writer.reset();
        writer.set_bitstream();
        writer.set_strip_high_ascii(self.config.profile.strip_high_ascii());

        // Fixed 3-long header (bytes 0..12 remain unscrambled per CL_ENCODE_START = 12).
        writer.write_long(self.server_id)?;
        writer.write_long(self.server_message_sequence)?;
        writer.write_long(self.server_command_sequence)?;

        // Write all unacknowledged reliable client commands.
        // Widen to i64 so `reliable_acknowledge == i32::MAX` can neither overflow nor wrap.
        let first_unacked = i64::from(self.reliable_acknowledge) + 1;
        for seq in first_unacked..=i64::from(self.reliable_sequence) {
            let seq = seq as i32;
            let cmd = &self.reliable_commands[(seq as usize) & (MAX_RELIABLE_COMMANDS - 1)];
            writer.write_byte(ClcOp::ClientCommand as u8)?;
            writer.write_long(seq)?;
            writer.write_string(cmd)?;
        }

        // Bundle redundant usercmds (`cl_packetdup + 1` frames back, up to MAX_PACKET_USERCMDS).
        let packet_dup = self.config.packet_dup.min(5) as i32;
        let old_packet_idx = ((outgoing_sequence - 1 - packet_dup) as usize) & PACKET_MASK;
        let mut count = self.cmd_number - self.out_packets[old_packet_idx].cmd_number;
        if count > MAX_PACKET_USERCMDS as i32 {
            count = MAX_PACKET_USERCMDS as i32;
        }

        if count >= 1 {
            let demo_waiting = self.demo.as_ref().is_some_and(|d| d.waiting);
            let need_no_delta = force_no_delta
                || demo_waiting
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
            key ^= msg_hash_key(last_server_cmd, 32, self.config.profile.strip_high_ascii());

            let mut prev = UserCmd::default();
            for i in 0..count {
                let idx = ((self.cmd_number - count + i + 1) as usize) & CMD_MASK;
                let cmd = self.usercmds[idx];
                write_delta_usercmd_key(writer, key, &prev, &cmd)?;
                prev = cmd;
            }
        }

        writer.write_byte(ClcOp::Eof as u8)?;

        // Record outgoing packet metadata before Netchan increments outgoing_sequence. The
        // server time is always the latest usercmd's, even for reliable-only / keepalive packets
        // that carry no usercmds, so they cannot match every snapshot with a fake ~0 ms ping.
        let out_idx = (outgoing_sequence as usize) & PACKET_MASK;
        self.out_packets[out_idx] = OutPacket {
            cmd_number: self.cmd_number,
            server_time: self.usercmds[(self.cmd_number as usize) & CMD_MASK].server_time,
            sent_at: Some(Instant::now()),
        };

        // Scramble payload in place starting at byte 12 (`CL_Netchan_Encode`).
        let server_cmds = &self.server_commands;
        netchan_encode_from_header(
            writer.as_bytes_mut(),
            self.challenge,
            self.config.profile.strip_high_ascii(),
            |rel_ack| server_cmds[(rel_ack as usize) & (MAX_RELIABLE_COMMANDS - 1)].as_slice(),
        )?;

        Ok(())
    }

    /// Build a complete XOR-encoded client message payload (`CL_WritePacket` + `CL_Netchan_Encode`),
    /// ready to be framed by [`Netchan::transmit_all`].
    pub fn build_client_packet(&mut self, force_no_delta: bool) -> Result<Vec<u8>, NetError> {
        self.build_client_packet_in_scratch(force_no_delta)?;
        Ok(self.tx_writer.as_bytes().to_vec())
    }

    /// Build, scramble, frame via Netchan, and transmit a client packet to the server.
    pub fn send_packet(&mut self, force_no_delta: bool) -> Result<(), NetError> {
        let server_addr = self
            .server_addr
            .ok_or(NetError::InvalidState("not connected to a server"))?;
        self.build_client_packet_in_scratch(force_no_delta)?;
        let mut more = {
            let netchan = self
                .netchan
                .as_mut()
                .ok_or(NetError::InvalidState("netchan not initialized"))?;
            netchan.transmit_into(self.tx_writer.as_bytes(), &mut self.tx_dgram_buf)?
        };
        Self::send_raw_parts(
            &self.transport,
            &mut self.net_sim,
            &self.tx_dgram_buf,
            server_addr,
        )?;
        while more {
            let emitted = {
                let netchan = self
                    .netchan
                    .as_mut()
                    .ok_or(NetError::InvalidState("netchan not initialized"))?;
                netchan.transmit_next_fragment_into(&mut self.tx_dgram_buf)
            };
            if !emitted {
                break;
            }
            Self::send_raw_parts(
                &self.transport,
                &mut self.net_sim,
                &self.tx_dgram_buf,
                server_addr,
            )?;
            more = self.netchan.as_ref().is_some_and(|n| n.unsent_fragments);
        }
        self.last_packet_sent = Instant::now();
        self.last_packet_realtime_ms = self.frame_realtime_ms;
        Ok(())
    }

    /// Poll the non-blocking UDP socket, drive handshake retransmits, `cl_timeout`, delayed
    /// simulated packets and state transitions, and return all decoded [`ClientEvent`]s.
    /// Call once per frame.
    ///
    /// Like `CL_PacketEvent`, a malformed or unexpected datagram (from any peer) is logged and
    /// dropped without discarding events already decoded this frame, aborting the socket
    /// drain, or skipping `cl_timeout`. Send failures are logged the same way
    /// (`NET_SendPacket` only prints). At most [`MAX_DATAGRAMS_PER_POLL`] datagrams are read
    /// per call.
    pub fn poll(&mut self) -> Result<Vec<ClientEvent>, NetError> {
        let mut events = Vec::new();

        let now = Instant::now();
        if let Err(err) = self.flush_delayed_packets(now) {
            debug!(%err, "failed to send delayed packet");
        }
        self.pending_queries
            .retain(|(_, sent)| now.saturating_duration_since(*sent) < QUERY_TIMEOUT);

        // Handle handshake OOB retransmissions (`CL_CheckForResend`).
        if matches!(
            self.state,
            ConnectionState::Challenging | ConnectionState::Connecting
        ) && self.last_handshake_send.elapsed() >= self.config.retransmit_interval
        {
            let resend = match self.state {
                ConnectionState::Challenging => self.send_getchallenge(),
                ConnectionState::Connecting if self.awaiting_info => self.send_handshake_getinfo(),
                ConnectionState::Connecting => self.send_connect(),
                _ => Ok(()),
            };
            if let Err(err) = resend {
                debug!(%err, "handshake retransmit failed");
            }
        }

        // Drain queued UDP datagrams without blocking, bounded per frame.
        for _ in 0..MAX_DATAGRAMS_PER_POLL {
            let mut buf = std::mem::take(&mut self.recv_buf);
            let recv_result = self.transport.try_recv_from(&mut buf);
            match recv_result {
                Ok(Some((len, from))) => {
                    let process_res = self.handle_datagram(from, &buf[..len], &mut events);
                    self.recv_buf = buf;
                    if let Err(err) = process_res {
                        debug!(%err, %from, len, "dropping bad datagram");
                    }
                }
                Ok(None) => {
                    self.recv_buf = buf;
                    break;
                }
                Err(err) => {
                    // e.g. ICMP port-unreachable surfacing as `ConnectionReset`: keep the events
                    // decoded so far and still run the timeout check.
                    self.recv_buf = buf;
                    debug!(%err, "UDP receive error");
                    break;
                }
            }
        }

        self.check_timeout(&mut events);
        Ok(events)
    }

    /// `CL_CheckTimeout`: drop after more than [`TIMEOUT_FRAME_COUNT`] consecutive polls past
    /// `cl_timeout` without a server packet.
    fn check_timeout(&mut self, events: &mut Vec<ClientEvent>) {
        if self.state >= ConnectionState::Connected
            && self.last_packet_recv.elapsed() > self.config.timeout
        {
            self.timeout_count += 1;
            if self.timeout_count > TIMEOUT_FRAME_COUNT {
                self.abort_connection(TIMEOUT_MESSAGE.to_owned(), events);
            }
        } else {
            self.timeout_count = 0;
        }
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

        let sequence = {
            let Some(netchan) = self.netchan.as_mut() else {
                return Ok(());
            };
            match netchan.process_into(datagram, &mut self.rx_payload_buf)? {
                Some(header) => header.sequence,
                None => return Ok(()),
            }
        };

        let strip_high_ascii = self.config.profile.strip_high_ascii();
        let reliable_cmds = &self.reliable_commands;
        let _header_rel_ack = netchan_decode_from_header(
            &mut self.rx_payload_buf,
            self.challenge,
            sequence,
            strip_high_ascii,
            |rel_ack| reliable_cmds[(rel_ack as usize) & (MAX_RELIABLE_COMMANDS - 1)].as_str(),
        )?;

        // Only an accepted, in-order, decodable packet proves the server is alive: runts,
        // duplicates and incomplete fragments must not extend `cl_timeout` or the OOB
        // `disconnect` anti-spoof window.
        self.last_packet_recv = Instant::now();
        self.server_message_sequence = sequence;

        let parsed = {
            let mut reader = MsgReader::new(&self.rx_payload_buf);
            parse_server_message_shared(
                &mut reader,
                sequence,
                &mut self.server_command_sequence,
                &mut self.snapshot_history,
                self.config.profile,
            )?
        };

        // A server can never acknowledge more than we sent; clamping also keeps the
        // retransmit range in `build_client_packet_in_scratch` bounded.
        self.reliable_acknowledge = parsed.reliable_acknowledge.min(self.reliable_sequence);
        let oldest_kept = self
            .reliable_sequence
            .saturating_sub(MAX_RELIABLE_COMMANDS as i32);
        if self.reliable_acknowledge < oldest_kept {
            self.reliable_acknowledge = self.reliable_sequence;
        }

        // `CL_PacketEvent` → `CL_WriteDemoMessage` once the message has been parsed.
        let has_uncompressed_snapshot = parsed
            .events
            .iter()
            .any(|ev| matches!(ev, SharedServerEvent::Snapshot(snap) if snap.delta_num <= 0));
        let has_gamestate = parsed
            .events
            .iter()
            .any(|ev| matches!(ev, SharedServerEvent::Gamestate(_)));
        Self::record_demo_message_flags(
            &mut self.demo,
            sequence,
            &self.rx_payload_buf,
            has_uncompressed_snapshot,
            has_gamestate,
        );

        // `parse_server_message_shared` already advanced `self.server_command_sequence` past
        // every gamestate / server command in this packet; event dispatch must not rewind it.
        let mut send_cp = false;
        for ev in parsed.events {
            match ev {
                SharedServerEvent::Gamestate(gs) => {
                    self.server_id = gs.server_id();
                    self.client_num = gs.client_num;
                    self.checksum_feed = gs.checksum_feed;
                    self.server_command_filter.reset(gs.server_command_sequence);
                    self.latest_gamestate = Some(gs.clone());
                    // `CL_ClearState`: a new gamestate restarts the client's view of time and
                    // forgets the previous map's usercmds and outgoing packet history.
                    self.clock.reset();
                    self.last_packet_realtime_ms = None;
                    self.last_snapshot_message_num = None;
                    for cmd in &mut self.usercmds {
                        *cmd = UserCmd::default();
                    }
                    self.cmd_number = 0;
                    for pkt in &mut self.out_packets {
                        *pkt = OutPacket::default();
                    }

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
                        // Transmit once the whole packet has been processed.
                        send_cp = true;
                    }
                }
                SharedServerEvent::ServerCommand {
                    sequence,
                    command,
                    raw,
                } => {
                    let idx = (sequence as usize) & (MAX_RELIABLE_COMMANDS - 1);
                    self.server_commands[idx] = raw;

                    if !self.execute_server_command(sequence, &command, events) {
                        // Connection dropped; ignore the rest of this message.
                        return Ok(());
                    }
                }
                SharedServerEvent::Download(dl) => {
                    self.dispatch_download_event(dl, events);
                }
                SharedServerEvent::Snapshot(snap) => {
                    if snap.valid {
                        self.record_snapshot_stats(&snap);
                        self.clock.on_snapshot(snap.server_time, snap.snap_flags);
                        // `CL_FirstSnapshot` ignores snapshots without entities.
                        if self.state == ConnectionState::Primed
                            && snap.snap_flags & SNAPFLAG_NOT_ACTIVE == 0
                        {
                            self.transition(ConnectionState::Active, events);
                        }
                    }
                    events.push(ClientEvent::Snapshot(Arc::unwrap_or_clone(snap)));
                }
            }
        }

        if send_cp && let Err(err) = self.send_packet(true) {
            debug!(%err, "failed to send pure checksum packet");
        }

        Ok(())
    }

    fn dispatch_download_event(&mut self, dl: DownloadMessage, events: &mut Vec<ClientEvent>) {
        if !self.config.www_download_enabled()
            && let DownloadMessage::WwwRedirect { url, .. } = &dl
        {
            if self.www_declined_url.as_deref() != Some(url.as_str()) {
                debug!("cl_wwwDownload is 0; declining HTTP redirect");
                // `SV_WWWDownload_f` only accepts `fail` after an `ack` (`bWWWing`) and drops
                // the client with "unexpected wwwdl fail" otherwise; `CL_ParseDownload` always
                // acknowledges the redirect before failing it (#244).
                let _ = self.queue_reliable_command("wwwdl ack");
                let _ = self.queue_reliable_command("wwwdl fail");
                self.www_declined_url = Some(url.clone());
            }
        } else {
            events.push(ClientEvent::Download(dl));
        }
    }

    /// Compute `cl.snap.ping` and lagometer data for a freshly parsed valid snapshot.
    fn record_snapshot_stats(&mut self, snap: &Snapshot) {
        let mut ping_ms = UNKNOWN_PING;
        if let Some(netchan) = &self.netchan {
            for i in 0..PACKET_BACKUP {
                let idx = ((netchan.outgoing_sequence - 1 - i as i32) as usize) & PACKET_MASK;
                let pkt = self.out_packets[idx];
                // Slots never sent (e.g. cleared by a new gamestate) carry no timing.
                let Some(sent_at) = pkt.sent_at else {
                    continue;
                };
                if snap.player_state.command_time >= pkt.server_time {
                    ping_ms = i32::try_from(sent_at.elapsed().as_millis()).unwrap_or(i32::MAX);
                    break;
                }
            }
        }
        let dropped_packets = self
            .last_snapshot_message_num
            .map_or(0, |prev| (snap.message_num - prev - 1).max(0));
        self.last_snapshot_message_num = Some(snap.message_num);

        if self.snapshot_stats.len() >= SNAPSHOT_STATS_CAPACITY {
            self.snapshot_stats.pop_front();
        }
        self.snapshot_stats.push_back(SnapshotStats {
            message_num: snap.message_num,
            server_time: snap.server_time,
            ping_ms,
            snap_flags: snap.snap_flags,
            rate_delayed: snap.snap_flags & SNAPFLAG_RATE_DELAYED != 0,
            dropped_packets,
        });
    }

    fn handle_oob(
        &mut self,
        from: SocketAddr,
        datagram: &[u8],
        events: &mut Vec<ClientEvent>,
    ) -> Result<(), NetError> {
        let ping_ms = self.last_handshake_send.elapsed().as_millis() as u32;
        // Malformed OOB packets can come from anyone on the internet: drop them quietly.
        let pkt = match parse_oob_packet(datagram, from, ping_ms) {
            Ok(pkt) => pkt,
            Err(err) => {
                trace!(%err, %from, "ignoring malformed OOB packet");
                return Ok(());
            }
        };

        match pkt {
            OobPacket::ChallengeResponse(ch) => {
                if self.state != ConnectionState::Challenging {
                    events.push(ClientEvent::Oob(OobPacket::ChallengeResponse(ch)));
                } else if self.server_addr == Some(from) {
                    self.accept_challenge(from, ch, events)?;
                } else {
                    self.probe_challenge_handoff(from, ch);
                }
            }
            OobPacket::ConnectResponse => {
                if self.state == ConnectionState::Connecting && self.server_addr == Some(from) {
                    self.awaiting_info = false;
                    self.netchan = Some(Netchan::new_client(self.config.qport));
                    self.last_packet_recv = Instant::now();
                    self.transition(ConnectionState::Connected, events);
                    // Send initial packet immediately so server responds with svc_gamestate.
                    self.send_packet(true)?;
                } else {
                    events.push(ClientEvent::Oob(OobPacket::ConnectResponse));
                }
            }
            OobPacket::InfoResponse(mut info) => {
                if self.state == ConnectionState::Connecting
                    && self.awaiting_info
                    && self.server_addr == Some(from)
                {
                    self.handle_handshake_info(&info, events)?;
                } else if let Some(ch) = self.confirmed_handoff(from, &info) {
                    self.accept_challenge(from, ch, events)?;
                } else {
                    if let Some(ms) = self.take_query_ping(from) {
                        info.ping_ms = ms;
                    }
                    events.push(ClientEvent::Oob(OobPacket::InfoResponse(info)));
                }
            }
            OobPacket::StatusResponse(mut status) => {
                if let Some(ms) = self.take_query_ping(from) {
                    status.ping_ms = ms;
                }
                events.push(ClientEvent::Oob(OobPacket::StatusResponse(status)));
            }
            OobPacket::Disconnect(reason) => {
                if self.state == ConnectionState::Disconnected || self.server_addr != Some(from) {
                    events.push(ClientEvent::Oob(OobPacket::Disconnect(reason)));
                } else if self.state >= ConnectionState::Connected
                    && self.last_packet_recv.elapsed() < DISCONNECT_SPOOF_WINDOW
                {
                    // Sequenced packets arrived recently: possibly a spoofed disconnect.
                    debug!(
                        ?reason,
                        "ignoring OOB disconnect within the anti-spoof window"
                    );
                } else {
                    warn!(?reason, "received OOB disconnect from server");
                    let reason = reason.unwrap_or_else(|| UNKNOWN_DISCONNECT_MESSAGE.to_owned());
                    self.abort_connection(reason, events);
                }
            }
            OobPacket::Print(message) => self.handle_print(from, message, events),
            OobPacket::Echo(payload) => {
                if self.is_trusted_peer(from) {
                    let args = CmdArgs::tokenize(&payload);
                    let reply = build_oob_print(args.argv(0));
                    self.send_raw(&reply, from)?;
                } else {
                    trace!("ignoring echo from untrusted peer {from}");
                }
            }
            other => {
                events.push(ClientEvent::Oob(other));
            }
        }
        Ok(())
    }

    /// Takes the challenge (`CA_CONNECTING` -> `CA_CHALLENGING`) and starts the `getinfo` /
    /// `connect` step. As in ET (`clc.serverAddress = *from`), the responder becomes the server
    /// address: every later handshake step and the netchan are bound to it.
    fn accept_challenge(
        &mut self,
        from: SocketAddr,
        ch: ChallengeResponse,
        events: &mut Vec<ClientEvent>,
    ) -> Result<(), NetError> {
        if self.pending_handoff.take().is_some() {
            // Drop the "challenge from unexpected address" notice.
            self.server_message = None;
        }
        self.server_addr = Some(from);
        self.challenge = ch.challenge;
        self.only_visible_clients = ch.only_visible_clients;
        self.last_packet_recv = Instant::now();
        events.push(ClientEvent::ChallengeReceived(ch));
        self.transition(ConnectionState::Connecting, events);
        if self.config.detect_profile {
            self.awaiting_info = true;
            self.send_handshake_getinfo()
        } else {
            self.send_connect()
        }
    }

    /// `challengeResponse` from an address other than the one dialled while `Challenging`
    /// (#245). ET adopts the responder's address ("allows a server proxy to hand off
    /// connections"), which multi-homed servers bound to `0.0.0.0` rely on: they answer from
    /// their primary IP even when a secondary IP or a DNS alias was dialled.
    ///
    /// Following any sender blindly would let an off-path host that guesses our port redirect
    /// the handshake and collect our `connect` userinfo (password, GUID), so the hand-off is
    /// bounded:
    /// - only before `getinfo` / `connect` is sent, and a reply from the dialled address
    ///   always wins;
    /// - the new address must echo a random nonce: it is sent `getinfo <nonce>` and its
    ///   `infoResponse` has to carry it as `challenge` (`SVC_Info` echoes its argument), which
    ///   a spoofed or blind reply cannot do ([`Self::confirmed_handoff`]);
    /// - at most one probe per retransmit interval, so a flood can neither replace the probe
    ///   nor make us reflect a request per spoofed packet.
    ///
    /// While unconfirmed, [`Self::server_message`] reads "challenge from unexpected address
    /// ..." instead of the handshake hanging silently.
    fn probe_challenge_handoff(&mut self, from: SocketAddr, ch: ChallengeResponse) {
        let now = Instant::now();
        if self.pending_handoff.as_ref().is_some_and(|pending| {
            now.saturating_duration_since(pending.probed_at) < self.config.retransmit_interval
        }) {
            debug!(%from, "hand-off already being verified; ignoring challengeResponse");
            return;
        }
        warn!(%from, "challenge from unexpected address; verifying hand-off");
        self.server_message = Some(format!("challenge from unexpected address {from}"));
        let nonce = (crate::entropy::random_u32() & 0x7fff_ffff).to_string();
        if let Err(err) = self.send_raw(&build_getinfo(Some(&nonce)), from) {
            debug!(%err, %from, "failed to probe hand-off address");
        }
        self.pending_handoff = Some(PendingHandoff {
            addr: from,
            response: ch,
            nonce,
            probed_at: now,
        });
    }

    /// The pending hand-off's challenge when `info` is its probe reply: from the same address
    /// and echoing our nonce.
    fn confirmed_handoff(&self, from: SocketAddr, info: &ServerInfo) -> Option<ChallengeResponse> {
        if self.state != ConnectionState::Challenging {
            return None;
        }
        let pending = self.pending_handoff.as_ref()?;
        if pending.addr != from || info.info.get("challenge") != Some(pending.nonce.as_str()) {
            return None;
        }
        debug!(%from, "server handed the connection off; following it");
        Some(pending.response)
    }

    /// `CL_ServerInfoPacketCheck` during `CA_CHALLENGING_INFO`: verify the protocol, parse the
    /// user agent, pick the profile and send `connect` immediately.
    fn handle_handshake_info(
        &mut self,
        info: &ServerInfo,
        events: &mut Vec<ClientEvent>,
    ) -> Result<(), NetError> {
        let protocol = info
            .info
            .get("protocol")
            .and_then(|p| p.trim().parse::<i64>().ok())
            .unwrap_or(0);
        if protocol != i64::from(PROTOCOL_VERSION) {
            self.abort_connection(
                format!(
                    "Game server uses unsupported protocol: {protocol}, expected {PROTOCOL_VERSION}"
                ),
                events,
            );
            return Ok(());
        }

        let agent = UserAgent::parse(info.info.get("version").unwrap_or_default());
        let profile = agent.profile();
        if profile != self.config.profile {
            debug!(?profile, version = %agent.string, "server user agent selects protocol profile");
        }
        self.config.profile = profile;
        self.server_agent = Some(agent.clone());
        self.awaiting_info = false;
        events.push(ClientEvent::ProfileDetected { profile, agent });
        self.send_connect()
    }

    /// `CL_PrintPacket`: prints are accepted from the server and the rcon target only. Error
    /// markups and `et://` redirects end the connection; while handshaking any server print
    /// (`Server is full.`, ban messages) ends the attempt instead of retrying.
    fn handle_print(&mut self, from: SocketAddr, message: String, events: &mut Vec<ClientEvent>) {
        if !self.is_trusted_peer(from) {
            trace!("ignoring print from untrusted peer {from}");
            return;
        }
        let print = ServerPrint::classify(&message);
        let from_server =
            self.server_addr == Some(from) && self.state != ConnectionState::Disconnected;
        let handshaking = matches!(
            self.state,
            ConnectionState::Challenging | ConnectionState::Connecting
        );
        if from_server && (print.is_error() || handshaking) {
            if let ServerPrint::Redirect(url) = &print {
                events.push(ClientEvent::Redirect(url.clone()));
            }
            self.abort_connection(print.user_message(), events);
        } else {
            events.push(ClientEvent::Print { from, message });
        }
    }

    fn is_trusted_peer(&self, from: SocketAddr) -> bool {
        self.server_addr == Some(from) || self.rcon_addr == Some(from)
    }

    /// End the connection with a user-facing reason (`Com_Error(ERR_DROP)` / `CL_Disconnect`).
    fn abort_connection(&mut self, reason: String, events: &mut Vec<ClientEvent>) {
        warn!(%reason, "connection ended");
        self.server_message = Some(reason.clone());
        self.reset_session();
        events.push(ClientEvent::Disconnected(Some(reason)));
    }

    fn track_query(&mut self, to: SocketAddr) {
        self.pending_queries.retain(|(addr, _)| *addr != to);
        if self.pending_queries.len() >= MAX_PENDING_QUERIES {
            self.pending_queries.remove(0);
        }
        self.pending_queries.push((to, Instant::now()));
    }

    fn take_query_ping(&mut self, from: SocketAddr) -> Option<u32> {
        let idx = self.pending_queries.iter().position(|(a, _)| *a == from)?;
        let (_, sent) = self.pending_queries.remove(idx);
        Some(u32::try_from(sent.elapsed().as_millis()).unwrap_or(u32::MAX))
    }

    /// Re-bind the socket if `peer` is of a different address family (only while disconnected).
    fn ensure_socket_family(&mut self, peer: SocketAddr) -> Result<(), NetError> {
        if self.transport.local_addr().is_ipv4() == peer.is_ipv4() {
            return Ok(());
        }
        if self.state != ConnectionState::Disconnected {
            return Err(NetError::BadAddress(format!(
                "{peer}: address family differs from the active connection"
            )));
        }
        self.transport =
            UdpTransport::bind(unspecified_bind_for(&peer), self.config.transport.clone())?;
        debug!(local = %self.transport.local_addr(), "re-bound socket for {peer}");
        Ok(())
    }

    /// Send a datagram through the simulated loss / delay hook (`NET_SendPacket`).
    fn send_raw(&mut self, data: &[u8], to: SocketAddr) -> Result<(), NetError> {
        Self::send_raw_parts(&self.transport, &mut self.net_sim, data, to)
    }

    fn send_raw_parts(
        transport: &UdpTransport,
        net_sim: &mut PacketSimulator,
        data: &[u8],
        to: SocketAddr,
    ) -> Result<(), NetError> {
        if net_sim.is_passthrough() {
            transport.send_to(data, to)?;
            return Ok(());
        }
        let now = Instant::now();
        for (delayed, dst) in net_sim.take_due(now) {
            transport.send_to(&delayed, dst)?;
        }
        match net_sim.submit(data, to, now) {
            SimVerdict::Send => {
                transport.send_to(data, to)?;
            }
            SimVerdict::Drop => trace!(len = data.len(), "cl_packetloss: dropped packet"),
            SimVerdict::Delayed => {}
        }
        Ok(())
    }

    fn flush_delayed_packets(&mut self, now: Instant) -> Result<(), NetError> {
        for (data, to) in self.net_sim.take_due(now) {
            self.transport.send_to(&data, to)?;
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
        let fresh = sequence > self.server_command_filter.last_executed();
        match self.server_command_filter.process(sequence, command) {
            ServerCommandAction::Ignore => {
                // `//auth-srv` comment commands go to the auth handler (`Auth_Server_Command_f`).
                if fresh
                    && let Some(rest) = command.strip_prefix("//")
                    && CmdArgs::tokenize(rest).argv(0) == "auth-srv"
                {
                    self.auth_commands.push(rest.to_owned());
                }
            }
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
        self.send_raw(&pkt, addr)?;
        self.last_handshake_send = Instant::now();
        Ok(())
    }

    /// `getinfo <challenge>` during `CA_CHALLENGING_INFO`.
    fn send_handshake_getinfo(&mut self) -> Result<(), NetError> {
        let addr = self
            .server_addr
            .ok_or(NetError::InvalidState("missing server_addr"))?;
        let pkt = build_getinfo(Some(&self.challenge.to_string()));
        self.send_raw(&pkt, addr)?;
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

        let pkt = build_connect_packet(&userinfo)?;
        self.send_raw(&pkt, addr)?;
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

    /// Clear per-connection state. Keeps `server_name` (for `reconnect`), `server_message`,
    /// `rcon_addr` and pending `ping`/`serverstatus` queries.
    fn reset_session(&mut self) {
        // `CL_Disconnect` stops an active recording.
        if let Err(err) = self.stop_demo_recording() {
            warn!(%err, "failed to finish demo");
        }
        self.auth_commands.clear();
        self.state = ConnectionState::Disconnected;
        self.server_addr = None;
        self.netchan = None;
        self.awaiting_info = false;
        self.server_agent = None;
        self.timeout_count = 0;
        self.challenge = 0;
        self.only_visible_clients = false;
        self.pending_handoff = None;
        self.www_declined_url = None;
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
        self.last_snapshot_message_num = None;
        self.snapshot_stats.clear();
        self.clock.reset();
        self.last_packet_realtime_ms = None;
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
    last_server_command: impl AsRef<[u8]>,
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

        let key = checksum_feed
            ^ message_acknowledge
            ^ msg_hash_key(last_server_command, 32, profile.strip_high_ascii());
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
        // ...but `//auth-srv` reaches the auth handler, once.
        assert!(client.execute_server_command(1, "//auth-srv challenge 123", &mut events));
        assert!(client.execute_server_command(2, "//other 1", &mut events));
        assert_eq!(
            client.take_auth_commands(),
            vec!["auth-srv challenge 123".to_owned()]
        );
        assert!(client.take_auth_commands().is_empty());
    }

    #[test]
    fn userinfo_changes_queue_a_reliable_userinfo_command() {
        let mut client = test_client();
        let mut info = client.config().userinfo.clone();
        info.set("name", "Renamed").unwrap();
        // Disconnected: stored for the next `connect` only.
        assert!(client.update_userinfo(info.clone()).unwrap());
        assert_eq!(client.reliable_sequence, 0);

        client.state = ConnectionState::Active;
        assert!(!client.update_userinfo(info.clone()).unwrap(), "unchanged");
        info.set("name", "Renamed^1Again").unwrap();
        assert!(client.update_userinfo(info.clone()).unwrap());
        assert_eq!(client.reliable_sequence, 1);
        assert_eq!(
            client.reliable_commands[1],
            format!("userinfo \"{}\"", info.to_wire_string())
        );
        assert!(client.reliable_commands[1].contains(r"\name\Renamed^1Again"));
    }

    #[test]
    fn demo_recording_waits_for_uncompressed_snapshot_and_frames_messages() {
        use crate::demo::read_demo_messages;
        use crate::snapshot::ServerEvent;

        let mut client = test_client();
        let path = std::env::temp_dir()
            .join(format!("etgold-netclient-demo-{}", std::process::id()))
            .join("demos/test.dm_84");
        assert!(
            client.start_demo_recording(&path, "test").is_err(),
            "not in a level"
        );

        let mut gs = Gamestate::default();
        gs.configstrings.insert(0, r"\mapname\oasis".to_owned());
        client.latest_gamestate = Some(gs);
        client.state = ConnectionState::Active;
        client.server_message_sequence = 50;
        client.server_command_sequence = 7;
        client.start_demo_recording(&path, "test").unwrap();
        assert!(client.start_demo_recording(&path, "again").is_err());
        assert!(
            client
                .demo_status()
                .is_some_and(|s| s.waiting && s.name == "test")
        );

        let delta = ServerEvent::Snapshot(Snapshot {
            delta_num: 49,
            valid: true,
            ..Snapshot::default()
        });
        let full = ServerEvent::Snapshot(Snapshot {
            delta_num: -1,
            valid: true,
            ..Snapshot::default()
        });
        client.record_demo_message(51, &[1, 2, 3], std::slice::from_ref(&delta));
        // A map change before the first uncompressed snapshot is kept (#185).
        let new_map = ServerEvent::Gamestate(Gamestate::default());
        client.record_demo_message(52, &[9], std::slice::from_ref(&new_map));
        assert!(client.demo_status().is_some_and(|s| s.waiting));
        client.record_demo_message(53, &[1, 2, 3], std::slice::from_ref(&delta));
        client.record_demo_message(54, &[4, 5], std::slice::from_ref(&full));
        client.record_demo_message(55, &[6], std::slice::from_ref(&delta));
        assert!(client.demo_status().is_some_and(|s| !s.waiting));

        // Disconnecting finishes the file.
        client.disconnect().unwrap();
        assert!(client.demo_status().is_none());
        let records = read_demo_messages(&std::fs::read(&path).unwrap());
        assert_eq!(records.len(), 4);
        assert_eq!(
            records[0].0, 49,
            "header is stamped serverMessageSequence - 1"
        );
        assert_eq!(records[1], (52, vec![9]));
        assert_eq!(records[2], (54, vec![4, 5]));
        assert_eq!(records[3], (55, vec![6]));
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[bytes.len() - 8..], &[0xff; 8]);
        let _ = std::fs::remove_dir_all(path.parent().unwrap().parent().unwrap());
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

    // ---- Issue #51: connection lifecycle -------------------------------------------------

    use crate::protocol::PlayerState;

    fn loopback_server() -> UdpTransport {
        UdpTransport::bind(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            UdpTransportConfig::default(),
        )
        .unwrap()
    }

    fn loopback_client(config: NetClientConfig) -> NetClient {
        NetClient::new(SocketAddr::from(([127, 0, 0, 1], 0)), config).unwrap()
    }

    fn recv(server: &UdpTransport) -> Option<(Vec<u8>, SocketAddr)> {
        let mut buf = vec![0u8; MAX_MSGLEN];
        server
            .recv_with_timeout(&mut buf, Duration::from_millis(500))
            .unwrap()
            .map(|(n, from)| (buf[..n].to_vec(), from))
    }

    fn poll_until(
        client: &mut NetClient,
        mut pred: impl FnMut(&[ClientEvent]) -> bool,
    ) -> Vec<ClientEvent> {
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut all = Vec::new();
        while Instant::now() < deadline {
            all.extend(client.poll().unwrap());
            if pred(&all) {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        all
    }

    /// Drive challenge -> getinfo -> connect against a fake server advertising `version`.
    fn handshake_with_version(
        version: Option<&str>,
    ) -> (NetClient, UdpTransport, Vec<ClientEvent>) {
        let server = loopback_server();
        let mut client = loopback_client(NetClientConfig::default());
        client.connect(server.local_addr()).unwrap();
        let (pkt, client_addr) = recv(&server).expect("getchallenge");
        assert_eq!(pkt, b"\xff\xff\xff\xffgetchallenge");

        server
            .send_to(&build_oob_print("challengeResponse 1234"), client_addr)
            .unwrap();
        poll_until(&mut client, |evs| {
            evs.iter()
                .any(|e| matches!(e, ClientEvent::ChallengeReceived(_)))
        });
        assert!(client.awaiting_server_info());
        let (pkt, _) = recv(&server).expect("getinfo");
        assert_eq!(pkt, b"\xff\xff\xff\xffgetinfo 1234");
        assert_eq!(client.state(), ConnectionState::Connecting);

        let mut info = String::from("infoResponse\n\\protocol\\84\\gamename\\et");
        if let Some(v) = version {
            info.push_str(&format!("\\version\\{v}"));
        }
        server
            .send_to(&build_oob_print(&info), client_addr)
            .unwrap();
        let events = poll_until(&mut client, |evs| {
            evs.iter()
                .any(|e| matches!(e, ClientEvent::ProfileDetected { .. }))
        });
        let (pkt, _) = recv(&server).expect("connect");
        let ui = crate::oob::parse_connect_packet(&pkt).unwrap();
        assert_eq!(ui.get("challenge"), Some("1234"));
        (client, server, events)
    }

    #[test]
    fn getinfo_step_autodetects_etlegacy_and_260b() {
        let (client, _server, events) =
            handshake_with_version(Some("ET Legacy v2.83.2 linux-x86_64"));
        assert_eq!(client.config().profile, ProtocolProfile::EtLegacy);
        assert!(events.iter().any(|e| matches!(
            e,
            ClientEvent::ProfileDetected {
                profile: ProtocolProfile::EtLegacy,
                ..
            }
        )));

        let (client, _server, _) = handshake_with_version(None);
        assert_eq!(client.config().profile, ProtocolProfile::Et260b);
        assert_eq!(client.server_agent().map(|a| a.compatible), Some(0));
    }

    #[test]
    fn full_server_print_surfaces_reason_and_stops_retrying() {
        let (mut client, server, _) = handshake_with_version(Some("ET Legacy v2.83.2 x"));
        client.config_mut().retransmit_interval = Duration::from_millis(5);
        let client_addr = client.local_addr();
        server
            .send_to(&build_oob_print("print\nServer is full.\n"), client_addr)
            .unwrap();
        let events = poll_until(&mut client, |evs| {
            evs.iter()
                .any(|e| matches!(e, ClientEvent::Disconnected(_)))
        });
        assert!(events.contains(&ClientEvent::Disconnected(Some(
            "Server is full.".to_owned()
        ))));
        assert_eq!(client.state(), ConnectionState::Disconnected);
        assert_eq!(client.server_message(), Some("Server is full."));

        // Drain connect retransmits that raced with the rejection, then expect silence.
        let mut buf = vec![0u8; MAX_MSGLEN];
        while server
            .recv_with_timeout(&mut buf, Duration::from_millis(20))
            .unwrap()
            .is_some()
        {}
        std::thread::sleep(Duration::from_millis(20));
        client.poll().unwrap();
        assert!(
            server
                .recv_with_timeout(&mut buf, Duration::from_millis(50))
                .unwrap()
                .is_none(),
            "no handshake retransmits after rejection"
        );
    }

    #[test]
    fn protocol_mismatch_in_getinfo_aborts() {
        let server = loopback_server();
        let mut client = loopback_client(NetClientConfig::default());
        client.connect(server.local_addr()).unwrap();
        client.state = ConnectionState::Connecting;
        client.awaiting_info = true;
        let mut events = Vec::new();
        client
            .handle_oob(
                server.local_addr(),
                b"\xff\xff\xff\xffinfoResponse\n\\protocol\\83",
                &mut events,
            )
            .unwrap();
        assert_eq!(client.state(), ConnectionState::Disconnected);
        assert!(matches!(
            &events[..],
            [ClientEvent::Disconnected(Some(r))] if r.contains("unsupported protocol: 83")
        ));
    }

    fn connected_client(server: SocketAddr, state: ConnectionState) -> NetClient {
        let mut client = loopback_client(NetClientConfig::default());
        client.server_addr = Some(server);
        client.state = state;
        client
    }

    #[test]
    fn err_markups_and_redirects_end_the_connection() {
        let server = SocketAddr::from(([127, 0, 0, 1], 27960));
        let mut client = connected_client(server, ConnectionState::Active);
        let mut events = Vec::new();
        client
            .handle_oob(
                server,
                b"\xff\xff\xff\xffprint\n[err_dialog]Banned.\n",
                &mut events,
            )
            .unwrap();
        assert_eq!(
            events,
            vec![ClientEvent::Disconnected(Some("Banned.".to_owned()))]
        );

        let mut client = connected_client(server, ConnectionState::Connecting);
        let mut events = Vec::new();
        client
            .handle_oob(
                server,
                b"\xff\xff\xff\xffprint\net://10.0.0.1:27961\n",
                &mut events,
            )
            .unwrap();
        assert_eq!(
            events,
            vec![
                ClientEvent::Redirect("et://10.0.0.1:27961".to_owned()),
                ClientEvent::Disconnected(Some("et://10.0.0.1:27961".to_owned())),
            ]
        );

        // Plain prints while connected are just forwarded; prints from strangers are dropped.
        let mut client = connected_client(server, ConnectionState::Active);
        let mut events = Vec::new();
        client
            .handle_oob(server, b"\xff\xff\xff\xffprint\nhello\n", &mut events)
            .unwrap();
        let stranger = SocketAddr::from(([10, 9, 9, 9], 1));
        client
            .handle_oob(
                stranger,
                b"\xff\xff\xff\xffprint\n[err_dialog]x\n",
                &mut events,
            )
            .unwrap();
        assert_eq!(
            events,
            vec![ClientEvent::Print {
                from: server,
                message: "hello\n".to_owned()
            }]
        );
        assert_eq!(client.state(), ConnectionState::Active);
    }

    #[test]
    fn oob_disconnect_is_ignored_within_three_seconds_of_traffic() {
        let server = SocketAddr::from(([127, 0, 0, 1], 27960));
        let mut client = connected_client(server, ConnectionState::Active);
        client.last_packet_recv = Instant::now();
        let mut events = Vec::new();
        client
            .handle_oob(server, b"\xff\xff\xff\xffdisconnect", &mut events)
            .unwrap();
        assert!(events.is_empty());
        assert_eq!(client.state(), ConnectionState::Active);

        client.last_packet_recv = Instant::now() - Duration::from_secs(4);
        client
            .handle_oob(server, b"\xff\xff\xff\xffdisconnect", &mut events)
            .unwrap();
        assert_eq!(
            events,
            vec![ClientEvent::Disconnected(Some(
                UNKNOWN_DISCONNECT_MESSAGE.to_owned()
            ))]
        );
    }

    #[test]
    fn cl_timeout_disconnects_after_consecutive_frames() {
        let server = SocketAddr::from(([127, 0, 0, 1], 27960));
        let mut client = connected_client(server, ConnectionState::Active);
        client.config.timeout = Duration::from_secs(1);
        client.last_packet_recv = Instant::now() - Duration::from_secs(2);
        let mut events = Vec::new();
        for _ in 0..TIMEOUT_FRAME_COUNT {
            client.check_timeout(&mut events);
        }
        assert_eq!(client.state(), ConnectionState::Active);
        client.check_timeout(&mut events);
        assert_eq!(client.state(), ConnectionState::Disconnected);
        assert_eq!(
            events,
            vec![ClientEvent::Disconnected(Some(TIMEOUT_MESSAGE.to_owned()))]
        );
    }

    #[test]
    fn connection_interrupted_when_no_usercmd_in_backup_was_acknowledged() {
        let server = SocketAddr::from(([127, 0, 0, 1], 27960));
        let mut client = connected_client(server, ConnectionState::Active);
        client.snapshot_history.record(Snapshot {
            message_num: 1,
            server_time: 1000,
            player_state: PlayerState {
                command_time: 1000,
                ..PlayerState::default()
            },
            valid: true,
            ..Snapshot::default()
        });
        for i in 0..CMD_BACKUP as i32 {
            client.push_usercmd(UserCmd {
                server_time: 1001 + i * 8,
                ..UserCmd::default()
            });
        }
        let cg_time = 1001 + 64 * 8;
        assert!(client.connection_interrupted(cg_time));
        // map_restart guard: commands from the future relative to cg.time do not count.
        assert!(!client.connection_interrupted(1000));

        // Once the server acknowledged the oldest backed-up command, the HUD clears.
        client.snapshot_history.record(Snapshot {
            message_num: 2,
            server_time: 1050,
            player_state: PlayerState {
                command_time: 1001,
                ..PlayerState::default()
            },
            valid: true,
            ..Snapshot::default()
        });
        assert!(!client.connection_interrupted(cg_time));
    }

    #[test]
    fn qport_is_randomised() {
        let ports: Vec<u16> = (0..4).map(|_| NetClientConfig::default().qport).collect();
        assert!(ports.windows(2).any(|w| w[0] != w[1]), "{ports:?}");
    }

    #[test]
    fn rcon_works_unconnected_via_rcon_address_and_reply_is_printed() {
        let server = loopback_server();
        let mut client = loopback_client(NetClientConfig::default());
        assert!(matches!(
            client.send_rcon("", "status", ""),
            Err(NetError::Command(_))
        ));
        assert!(matches!(
            client.send_rcon("pw", "status", ""),
            Err(NetError::Command(_))
        ));

        let target = server.local_addr().to_string();
        assert_eq!(
            client.send_rcon("pw", "status", &target).unwrap(),
            server.local_addr()
        );
        let (pkt, client_addr) = recv(&server).expect("rcon packet");
        assert_eq!(pkt, b"\xff\xff\xff\xffrcon pw status\0");

        server
            .send_to(&build_oob_print("print\nmap: oasis\n"), client_addr)
            .unwrap();
        let events = poll_until(&mut client, |evs| !evs.is_empty());
        assert_eq!(
            events,
            vec![ClientEvent::Print {
                from: server.local_addr(),
                message: "map: oasis\n".to_owned()
            }]
        );
    }

    #[test]
    fn echo_is_answered_for_the_server_only() {
        let server = loopback_server();
        let mut client = connected_client(server.local_addr(), ConnectionState::Active);
        let mut events = Vec::new();
        client
            .handle_oob(
                server.local_addr(),
                b"\xff\xff\xff\xffecho abc123",
                &mut events,
            )
            .unwrap();
        let (pkt, _) = recv(&server).expect("echo reply");
        assert_eq!(pkt, b"\xff\xff\xff\xffabc123");
        assert!(events.is_empty());
    }

    #[test]
    fn ping_and_serverstatus_measure_round_trip() {
        let server = loopback_server();
        let mut client = loopback_client(NetClientConfig::default());
        assert!(client.send_server_status(None, AddressFamily::Any).is_err());

        client
            .send_ping(&server.local_addr().to_string(), AddressFamily::Any)
            .unwrap();
        let (pkt, client_addr) = recv(&server).expect("getinfo xxx");
        assert_eq!(pkt, b"\xff\xff\xff\xffgetinfo xxx");
        std::thread::sleep(Duration::from_millis(15));
        server
            .send_to(
                &build_oob_print("infoResponse\n\\protocol\\84\\hostname\\x"),
                client_addr,
            )
            .unwrap();
        let events = poll_until(&mut client, |evs| !evs.is_empty());
        let Some(ClientEvent::Oob(OobPacket::InfoResponse(info))) = events.first() else {
            panic!("expected infoResponse, got {events:?}");
        };
        assert!(info.ping_ms >= 10, "ping {}", info.ping_ms);

        client
            .send_server_status(Some(&server.local_addr().to_string()), AddressFamily::V4)
            .unwrap();
        let (pkt, _) = recv(&server).expect("getstatus");
        assert_eq!(pkt, b"\xff\xff\xff\xffgetstatus");
    }

    #[test]
    fn connect_to_hostname_and_reconnect() {
        let server = loopback_server();
        let mut client = loopback_client(NetClientConfig::default());
        let target = format!("localhost:{}", server.local_addr().port());
        let addr = client.connect_to(&target, AddressFamily::V4).unwrap();
        assert_eq!(addr, server.local_addr());
        assert_eq!(client.server_name(), Some(target.as_str()));
        assert_eq!(recv(&server).unwrap().0, b"\xff\xff\xff\xffgetchallenge");

        client.disconnect().unwrap();
        assert_eq!(client.reconnect().unwrap(), server.local_addr());
        assert_eq!(client.state(), ConnectionState::Challenging);
        assert_eq!(recv(&server).unwrap().0, b"\xff\xff\xff\xffgetchallenge");
    }

    #[test]
    fn connect_to_ipv6_literal_rebinds_socket_family() {
        let Ok(server) =
            UdpTransport::bind("[::1]:0".parse().unwrap(), UdpTransportConfig::default())
        else {
            eprintln!("SKIP: IPv6 loopback unavailable");
            return;
        };
        let mut client = loopback_client(NetClientConfig::default());
        assert!(client.local_addr().is_ipv4());
        let target = format!("[::1]:{}", server.local_addr().port());
        client.connect_to(&target, AddressFamily::Any).unwrap();
        assert!(client.local_addr().is_ipv6());
        let (pkt, from) = recv(&server).expect("getchallenge over IPv6");
        assert_eq!(pkt, b"\xff\xff\xff\xffgetchallenge");
        assert!(from.is_ipv6());
    }

    #[test]
    fn clientinfo_and_configstrings_text() {
        let server = SocketAddr::from(([127, 0, 0, 1], 27960));
        let mut client = connected_client(server, ConnectionState::Primed);
        client.server_name = Some("127.0.0.1:27960".to_owned());
        let text = client.clientinfo_text();
        assert!(text.contains("Server: 127.0.0.1:27960"));
        assert!(text.contains(&format!("{:<20}{}", "name", "ETGoldPlayer")));
        assert_eq!(client.configstrings_text(), None);

        let mut gs = Gamestate::default();
        gs.configstrings.insert(0, r"\mapname\oasis".to_owned());
        client.latest_gamestate = Some(gs);
        client.state = ConnectionState::Active;
        assert_eq!(
            client.configstrings_text().as_deref(),
            Some("   0: \\mapname\\oasis\n")
        );
    }

    #[test]
    fn simulated_full_packet_loss_drops_outgoing() {
        let server = loopback_server();
        let mut client = loopback_client(NetClientConfig {
            packet_loss: 100,
            ..NetClientConfig::default()
        });
        client.connect(server.local_addr()).unwrap();
        let mut buf = vec![0u8; 64];
        assert!(
            server
                .recv_with_timeout(&mut buf, Duration::from_millis(50))
                .unwrap()
                .is_none()
        );
        client.set_packet_simulation(0, Duration::ZERO);
        client.disconnect().unwrap();
        client.connect(server.local_addr()).unwrap();
        assert!(recv(&server).is_some());
    }

    // ---- Issue #50: clock & usercmd flags ------------------------------------------------

    #[test]
    fn pushed_usercmds_carry_drift_flags_once() {
        let mut client = test_client();
        client.clock_mut().set_cgame_flags(
            crate::clock::MASK_CGAMEFLAGS_SERVERTIMEDELTA_BACKWARD,
            crate::clock::MASK_CGAMEFLAGS_SERVERTIMEDELTA,
        );
        let n = client.push_usercmd(UserCmd::default());
        assert_eq!(client.usercmds[(n as usize) & CMD_MASK].flags, 0x4);
        let n = client.push_usercmd(UserCmd::default());
        assert_eq!(client.usercmds[(n as usize) & CMD_MASK].flags, 0);
    }

    #[test]
    fn snapshot_stats_record_ping_drops_and_rate_delay() {
        let mut client = test_client();
        let snap = |message_num, flags| Snapshot {
            message_num,
            server_time: message_num * 50,
            snap_flags: flags,
            valid: true,
            ..Snapshot::default()
        };
        client.record_snapshot_stats(&snap(5, 0));
        client.record_snapshot_stats(&snap(8, crate::clock::SNAPFLAG_RATE_DELAYED));
        let stats = client.drain_snapshot_stats();
        assert_eq!(stats.len(), 2);
        assert_eq!(stats[0].ping_ms, UNKNOWN_PING);
        assert_eq!(stats[1].dropped_packets, 2);
        assert!(stats[1].rate_delayed);
        assert!(client.last_snapshot_stats().is_none());
    }

    #[test]
    fn cl_www_download_zero_overrides_userinfo_and_declines_http_redirect() {
        let mut cvars = CvarRegistry::new();
        cvars
            .register(
                "cl_wwwDownload",
                "0",
                etgold_cvar::CvarFlags::ARCHIVE | etgold_cvar::CvarFlags::USERINFO,
            )
            .unwrap();
        let cfg = NetClientConfig::from_cvars(&cvars);
        assert_eq!(cfg.userinfo.get("cl_wwwDownload"), Some("0"));
        assert!(!cfg.www_download_enabled());

        // Even when registered without USERINFO, `sync_www_download_from_cvars` overrides "1".
        let mut non_userinfo = CvarRegistry::new();
        non_userinfo
            .register("cl_wwwDownload", "0", etgold_cvar::CvarFlags::ARCHIVE)
            .unwrap();
        let mut cfg2 = NetClientConfig::default();
        assert!(cfg2.www_download_enabled());
        cfg2.sync_www_download_from_cvars(&non_userinfo);
        assert_eq!(cfg2.userinfo.get("cl_wwwDownload"), Some("0"));
        assert!(!cfg2.www_download_enabled());

        // When cl_wwwDownload is 0, a server WWW redirect is declined with `wwwdl fail`.
        let mut client = loopback_client(cfg);
        let mut events = Vec::new();
        client.dispatch_download_event(
            DownloadMessage::WwwRedirect {
                url: "http://cdn.example.com/etmain/custom.pk3".to_owned(),
                size: 1024,
                flags: 0,
            },
            &mut events,
        );
        assert!(
            !events.iter().any(|e| matches!(
                e,
                ClientEvent::Download(DownloadMessage::WwwRedirect { .. })
            )),
            "HTTP redirect must not be emitted when cl_wwwDownload is 0"
        );
        // `wwwdl ack` first: the server drops a client sending `fail` before `ack` (#244).
        assert_eq!(client.reliable_sequence, 2);
        assert_eq!(client.reliable_commands[1], "wwwdl ack");
        assert_eq!(client.reliable_commands[2], "wwwdl fail");

        // A repeated redirect for the same URL is not declined a second time.
        let seq_after_decline = client.reliable_sequence;
        client.dispatch_download_event(
            DownloadMessage::WwwRedirect {
                url: "http://cdn.example.com/etmain/custom.pk3".to_owned(),
                size: 1024,
                flags: 0,
            },
            &mut events,
        );
        assert_eq!(client.reliable_sequence, seq_after_decline);

        // When cl_wwwDownload is 1, WWW redirect is forwarded normally.
        client.config_mut().set_www_download(true);
        client.dispatch_download_event(
            DownloadMessage::WwwRedirect {
                url: "http://cdn.example.com/etmain/custom.pk3".to_owned(),
                size: 1024,
                flags: 0,
            },
            &mut events,
        );
        assert!(matches!(
            events.last(),
            Some(ClientEvent::Download(DownloadMessage::WwwRedirect { .. }))
        ));
    }

    // ---- Issues #172 / #173 / #179: hostile peers and session state ---------------------

    use crate::netchan::{NetSource, netchan_decode};
    use crate::protocol::SvcOp;
    use crate::snapshot::write_gamestate;

    /// Frame a server -> client message whose body (starting with the `reliable_acknowledge`
    /// long) is emitted by `write`, XOR-scrambled against an empty client command.
    fn server_packet(
        sv: &mut Netchan,
        challenge: i32,
        write: impl FnOnce(&mut MsgWriter),
    ) -> Vec<u8> {
        let mut w = MsgWriter::new(MAX_MSGLEN);
        write(&mut w);
        w.write_byte(SvcOp::Eof as u8).unwrap();
        let mut payload = w.into_bytes();
        netchan_decode(&mut payload, challenge, sv.outgoing_sequence, "", false);
        sv.transmit(&payload).unwrap()
    }

    #[test]
    fn unconfirmed_challenge_response_from_unexpected_address_does_not_redirect() {
        let server = loopback_server();
        let mut client = loopback_client(NetClientConfig::default());
        client.connect(server.local_addr()).unwrap();
        let attacker = SocketAddr::from(([10, 6, 6, 6], 27960));
        let forged = b"\xff\xff\xff\xffchallengeResponse 12345";
        let mut events = Vec::new();
        client.handle_oob(attacker, forged, &mut events).unwrap();
        assert!(events.is_empty());
        assert_eq!(client.state(), ConnectionState::Challenging);
        assert_eq!(client.server_addr(), Some(server.local_addr()));
        assert_eq!(client.challenge(), 0);
        // Not a silent hang (#245): the connecting screen can tell why.
        assert_eq!(
            client.server_message(),
            Some("challenge from unexpected address 10.6.6.6:27960")
        );

        // Repeating the forged reply, or answering the probe without our nonce, confirms nothing.
        client.handle_oob(attacker, forged, &mut events).unwrap();
        let guessed = b"\xff\xff\xff\xffinfoResponse\n\\challenge\\12345\\protocol\\84";
        client.handle_oob(attacker, guessed, &mut events).unwrap();
        assert_eq!(client.state(), ConnectionState::Challenging);
        assert_eq!(client.server_addr(), Some(server.local_addr()));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, ClientEvent::ChallengeReceived(_)))
        );

        // The dialled server always wins and clears the notice.
        let real = b"\xff\xff\xff\xffchallengeResponse 54321";
        client
            .handle_oob(server.local_addr(), real, &mut events)
            .unwrap();
        assert_eq!(client.state(), ConnectionState::Connecting);
        assert_eq!(client.challenge(), 54321);
        assert_eq!(client.server_addr(), Some(server.local_addr()));
        assert_eq!(client.server_message(), None);
    }

    #[test]
    fn challenge_handoff_follows_an_address_that_echoes_the_nonce() {
        // A multi-homed server dialled on one IP answers from another (#245).
        let dialled = loopback_server();
        let handoff = loopback_server();
        let mut client = loopback_client(NetClientConfig::default());
        client.connect(dialled.local_addr()).unwrap();
        assert_eq!(recv(&dialled).unwrap().0, b"\xff\xff\xff\xffgetchallenge");

        let from = handoff.local_addr();
        let mut events = Vec::new();
        let response = b"\xff\xff\xff\xffchallengeResponse 777 1";
        client.handle_oob(from, response, &mut events).unwrap();
        assert!(events.is_empty());
        assert_eq!(client.server_addr(), Some(dialled.local_addr()));

        // The new address is probed with `getinfo <nonce>`...
        let (probe, _) = recv(&handoff).expect("hand-off probe");
        let nonce = probe
            .strip_prefix(&b"\xff\xff\xff\xffgetinfo "[..])
            .expect("getinfo probe");
        let nonce = std::str::from_utf8(nonce).unwrap().to_owned();
        assert!(nonce.parse::<u32>().is_ok(), "{nonce:?}");

        // ...and only an `infoResponse` echoing it from that address adopts it.
        let info = format!("infoResponse\n\\challenge\\{nonce}\\protocol\\84");
        let stranger = SocketAddr::from(([127, 0, 0, 1], 9));
        client
            .handle_oob(stranger, &build_oob_print(&info), &mut events)
            .unwrap();
        assert_eq!(client.state(), ConnectionState::Challenging);
        client
            .handle_oob(from, &build_oob_print(&info), &mut events)
            .unwrap();
        assert_eq!(client.state(), ConnectionState::Connecting);
        assert_eq!(client.server_addr(), Some(from));
        assert_eq!(client.challenge(), 777);
        assert!(client.only_visible_clients());
        assert_eq!(client.server_message(), None);
        assert!(
            events.contains(&ClientEvent::ChallengeReceived(ChallengeResponse {
                challenge: 777,
                only_visible_clients: true,
            }))
        );
        // Every later handshake step goes to the new address.
        assert_eq!(recv(&handoff).unwrap().0, b"\xff\xff\xff\xffgetinfo 777");
        assert!(silent(&dialled));
    }

    #[test]
    fn malformed_datagram_from_stranger_does_not_drop_earlier_events() {
        let server = loopback_server();
        let stranger = loopback_server();
        let mut client = loopback_client(NetClientConfig::default());
        client.connect(server.local_addr()).unwrap();
        let client_addr = client.local_addr();
        server
            .send_to(&build_oob_print("challengeResponse 1234"), client_addr)
            .unwrap();
        stranger
            .send_to(&build_oob_print("challengeResponse bad"), client_addr)
            .unwrap();
        // `poll_until` unwraps every `poll()`: an error here would fail the test.
        let events = poll_until(&mut client, |evs| {
            evs.iter()
                .any(|e| matches!(e, ClientEvent::ChallengeReceived(_)))
        });
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ClientEvent::ChallengeReceived(_)))
        );
        assert_eq!(client.state(), ConnectionState::Connecting);

        let mut events = Vec::new();
        client
            .handle_oob(
                stranger.local_addr(),
                b"\xff\xff\xff\xffchallengeResponse bad",
                &mut events,
            )
            .unwrap();
        assert!(events.is_empty());
    }

    #[test]
    fn rejected_sequenced_packets_do_not_refresh_last_packet_recv() {
        let server = SocketAddr::from(([127, 0, 0, 1], 27960));
        let mut client = connected_client(server, ConnectionState::Active);
        let mut chan = Netchan::new_client(1);
        chan.incoming_sequence = 10;
        client.netchan = Some(chan);
        let stale = Instant::now() - Duration::from_secs(10);
        client.last_packet_recv = stale;
        let mut events = Vec::new();
        // Runt packet.
        assert!(
            client
                .handle_datagram(server, &[1, 2, 3], &mut events)
                .is_err()
        );
        // Out-of-order / duplicate sequence.
        let mut dup = 5u32.to_le_bytes().to_vec();
        dup.extend_from_slice(&[0; 8]);
        client.handle_datagram(server, &dup, &mut events).unwrap();
        assert_eq!(client.last_packet_recv, stale);
        assert!(events.is_empty());
    }

    #[test]
    fn gamestate_resets_map_state_and_keeps_later_server_commands() {
        let server = loopback_server();
        let mut client = connected_client(server.local_addr(), ConnectionState::Connected);
        client.netchan = Some(Netchan::new_client(client.config.qport));
        for _ in 0..3 {
            client.push_usercmd(UserCmd {
                server_time: 600_000,
                ..UserCmd::default()
            });
        }
        client.out_packets[7] = OutPacket {
            cmd_number: 3,
            server_time: 600_000,
            sent_at: Some(Instant::now()),
        };

        let mut sv = Netchan::new(NetSource::Server, 0);
        let gs = Gamestate {
            server_command_sequence: 5,
            ..Gamestate::default()
        };
        let dgram = server_packet(&mut sv, 0, |w| {
            w.write_long(0).unwrap(); // reliable_acknowledge
            write_gamestate(w, &gs, ProtocolProfile::EtLegacy).unwrap();
            w.write_byte(SvcOp::ServerCommand as u8).unwrap();
            w.write_long(6).unwrap();
            w.write_string("print \"hi\"").unwrap();
        });
        let mut events = Vec::new();
        client
            .handle_datagram(server.local_addr(), &dgram, &mut events)
            .unwrap();

        assert!(
            events
                .iter()
                .any(|e| matches!(e, ClientEvent::Gamestate(_)))
        );
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ClientEvent::ServerCommand { sequence: 6, .. }))
        );
        // Not rewound to the gamestate's sequence (5).
        assert_eq!(client.server_command_sequence, 6);
        // `CL_ClearState`: previous map's usercmds and packet history are gone.
        assert_eq!(client.cmd_number, 0);
        assert!(client.usercmds.iter().all(|c| *c == UserCmd::default()));
        assert!(client.out_packets[7].sent_at.is_none());

        // The automatic `cp` goes out only after the whole message, acknowledging command 6.
        let (pkt, _) = recv(&server).expect("cp packet");
        let mut sv_in = Netchan::new(NetSource::Server, 0);
        let payload = sv_in.process(&pkt).unwrap().unwrap().payload;
        let mut r = MsgReader::new(&payload);
        r.read_long().unwrap(); // server_id
        r.read_long().unwrap(); // message acknowledge
        assert_eq!(r.read_long().unwrap(), 6);
    }

    #[test]
    fn bogus_reliable_acknowledge_is_clamped() {
        let server = SocketAddr::from(([127, 0, 0, 1], 27960));
        let mut client = connected_client(server, ConnectionState::Active);
        client.netchan = Some(Netchan::new_client(1));
        let mut sv = Netchan::new(NetSource::Server, 0);
        let dgram = server_packet(&mut sv, 0, |w| w.write_long(i32::MAX).unwrap());
        client
            .handle_datagram(server, &dgram, &mut Vec::new())
            .unwrap();
        // Nothing was ever sent: the acknowledge cannot exceed `reliable_sequence` (0).
        assert_eq!(client.reliable_acknowledge, 0);
        // Must neither panic nor loop over ~2^32 sequence numbers.
        client.build_client_packet(false).unwrap();
        assert_eq!(client.queue_reliable_command("say hi").unwrap(), 1);
    }

    #[test]
    fn keepalive_packets_stamp_latest_usercmd_server_time() {
        let mut client = test_client();
        let mut chan = Netchan::new_client(1);
        chan.outgoing_sequence = 5;
        client.netchan = Some(chan);
        client.push_usercmd(UserCmd {
            server_time: 1000,
            ..UserCmd::default()
        });
        // Every usercmd was already sent, so this packet carries none (`count == 0`).
        let old_idx = (5 - 1 - client.config.packet_dup as i32) as usize & PACKET_MASK;
        client.out_packets[old_idx].cmd_number = client.cmd_number;
        client.build_client_packet(false).unwrap();
        assert_eq!(client.out_packets[5].server_time, 1000);
    }

    #[test]
    fn build_move_message_honours_strip_high_ascii() {
        let cmd = UserCmd {
            server_time: 1234,
            forward_move: 127,
            ..UserCmd::default()
        };
        let build = |profile| {
            build_move_message(1, 2, 3, 4, "say caf\u{e9}", &[], &[cmd], false, profile).unwrap()
        };
        let legacy = build(ProtocolProfile::EtLegacy);
        let vanilla = build(ProtocolProfile::Et260b);
        assert_ne!(
            legacy, vanilla,
            "the usercmd key must depend on high-ASCII stripping"
        );
    }

    #[test]
    fn invalid_utf8_server_command_keys_usercmds_and_scramble_with_raw_bytes() {
        use crate::netchan::netchan_encode;

        // A Latin-1 name relayed by an ET:Legacy server, which does not strip high-ASCII for a
        // compatible client (#229).
        let raw: &[u8] = b"print \"J\xf6rg entered the game\"";
        let server = SocketAddr::from(([127, 0, 0, 1], 27960));
        let mut client = connected_client(server, ConnectionState::Active);
        client.netchan = Some(Netchan::new_client(1));
        let mut sv = Netchan::new(NetSource::Server, 0);
        let dgram = server_packet(&mut sv, 0, |w| {
            w.write_long(0).unwrap();
            w.write_byte(SvcOp::ServerCommand as u8).unwrap();
            w.write_long(1).unwrap();
            w.write_data(raw).unwrap();
            w.write_byte(0).unwrap();
        });
        client
            .handle_datagram(server, &dgram, &mut Vec::new())
            .unwrap();
        assert_eq!(client.server_command_sequence, 1);
        assert_eq!(client.server_commands[1], raw);

        let cmd = UserCmd {
            server_time: 5000,
            forward_move: 127,
            ..UserCmd::default()
        };
        client.push_usercmd(cmd);
        let packet = client.build_client_packet(false).unwrap();

        // What the server decodes with its own raw copy (`SV_Netchan_Decode`, `SV_UserMove`).
        let profile = client.config().profile;
        let expected = |server_cmd: &[u8]| {
            let mut msg =
                build_move_message(0, 1, 1, 0, server_cmd, &[], &[cmd], true, profile).unwrap();
            netchan_encode(&mut msg, 0, 0, 1, server_cmd, profile.strip_high_ascii());
            msg
        };
        assert_eq!(packet, expected(raw));
        let lossy = String::from_utf8_lossy(raw).into_owned();
        assert_ne!(
            packet,
            expected(lossy.as_bytes()),
            "U+FFFD would desync the keys"
        );
    }

    #[test]
    fn disconnect_is_transmitted_three_times() {
        let server = loopback_server();
        let mut client = connected_client(server.local_addr(), ConnectionState::Active);
        client.netchan = Some(Netchan::new_client(client.config.qport));
        client.disconnect().unwrap();
        assert_eq!(client.state(), ConnectionState::Disconnected);

        // `CL_Disconnect` writes the packet three times in case one is dropped (#234).
        let mut sv_in = Netchan::new(NetSource::Server, 0);
        for i in 0..DISCONNECT_PACKET_COUNT {
            let (pkt, _) = recv(&server).unwrap_or_else(|| panic!("disconnect packet {i}"));
            let mut payload = sv_in.process(&pkt).unwrap().expect("in order").payload;
            netchan_encode_from_header(&mut payload, 0, false, |_| "").unwrap();
            let mut r = MsgReader::new(&payload);
            r.read_long().unwrap(); // server_id
            r.read_long().unwrap(); // message acknowledge
            r.read_long().unwrap(); // reliable acknowledge
            assert_eq!(r.read_byte().unwrap(), ClcOp::ClientCommand as u8);
            assert_eq!(r.read_long().unwrap(), 1);
            assert_eq!(r.read_string().unwrap(), "disconnect");
        }
        assert!(silent(&server));
    }

    #[test]
    fn primed_client_stamps_usercmds_before_the_clock_starts() {
        let server = SocketAddr::from(([127, 0, 0, 1], 27960));
        let mut client = connected_client(server, ConnectionState::Connected);
        assert_eq!(
            client.usercmd_server_time(),
            None,
            "no usercmds before the gamestate"
        );

        // ET:Legacy sends a primed client no snapshot until its first usercmd (#225).
        client.state = ConnectionState::Primed;
        assert!(!client.clock().is_active());
        assert_eq!(client.usercmd_server_time(), Some(0));

        // Vanilla's `SNAPFLAG_NOT_ACTIVE` snapshots keep the clock inactive but give a time.
        client.snapshot_history.record(Snapshot {
            message_num: 1,
            server_time: 4200,
            snap_flags: SNAPFLAG_NOT_ACTIVE,
            valid: true,
            ..Snapshot::default()
        });
        assert_eq!(client.usercmd_server_time(), Some(4200));

        // Such a usercmd goes out as a move, behind the queued `cp`.
        client.netchan = Some(Netchan::new_client(1));
        client.queue_reliable_command("cp 0 @ 0").unwrap();
        let server_time = client.usercmd_server_time().unwrap();
        client.push_usercmd(UserCmd {
            server_time,
            ..UserCmd::default()
        });
        let mut payload = client.build_client_packet(false).unwrap();
        netchan_encode_from_header(&mut payload, 0, false, |_| "").unwrap();
        let mut r = MsgReader::new(&payload);
        for _ in 0..3 {
            r.read_long().unwrap();
        }
        assert_eq!(r.read_byte().unwrap(), ClcOp::ClientCommand as u8);
        r.read_long().unwrap();
        assert_eq!(r.read_string().unwrap(), "cp 0 @ 0");
        assert_eq!(r.read_byte().unwrap(), ClcOp::MoveNoDelta as u8);
        assert_eq!(r.read_byte().unwrap(), 1);
    }

    // ---- Issue #186: OOB and sequenced packets from strangers --------------------------------

    fn silent(sock: &UdpTransport) -> bool {
        let mut buf = vec![0u8; MAX_MSGLEN];
        let wait = Duration::from_millis(100);
        sock.recv_with_timeout(&mut buf, wait).unwrap().is_none()
    }

    #[test]
    fn echo_from_an_untrusted_peer_is_not_reflected() {
        let server = loopback_server();
        let stranger = loopback_server();
        let mut client = connected_client(server.local_addr(), ConnectionState::Active);
        let mut events = Vec::new();
        let echo = b"\xff\xff\xff\xffecho reflected";
        let from = stranger.local_addr();
        client.handle_oob(from, echo, &mut events).unwrap();
        assert!(silent(&stranger), "no reflection to a stranger");
        assert!(silent(&server));
        assert!(events.is_empty());

        // The rcon target is trusted like the server (`CL_ConnectionlessPacket`).
        client.rcon_addr = Some(from);
        client.handle_oob(from, echo, &mut events).unwrap();
        let (pkt, _) = recv(&stranger).expect("echo reply to the rcon target");
        assert_eq!(pkt, b"\xff\xff\xff\xffreflected");
    }

    #[test]
    fn connect_response_from_a_stranger_does_not_open_the_netchan() {
        let server = loopback_server();
        let stranger = SocketAddr::from(([10, 6, 6, 6], 27960));
        let mut client = connected_client(server.local_addr(), ConnectionState::Connecting);
        let mut events = Vec::new();
        let pkt = b"\xff\xff\xff\xffconnectResponse";
        client.handle_oob(stranger, pkt, &mut events).unwrap();
        assert_eq!(client.state(), ConnectionState::Connecting);
        assert!(client.netchan().is_none());
        assert_eq!(events, vec![ClientEvent::Oob(OobPacket::ConnectResponse)]);
        assert!(silent(&server), "no netchan packet yet");

        events.clear();
        let server_addr = server.local_addr();
        client.handle_oob(server_addr, pkt, &mut events).unwrap();
        assert_eq!(client.state(), ConnectionState::Connected);
        assert!(client.netchan().is_some());
        assert!(recv(&server).is_some(), "first netchan packet");
    }

    #[test]
    fn handshake_info_response_from_a_stranger_is_not_trusted() {
        let server = loopback_server();
        let stranger = SocketAddr::from(([10, 6, 6, 6], 27960));
        let mut client = connected_client(server.local_addr(), ConnectionState::Connecting);
        client.awaiting_info = true;
        let mut events = Vec::new();
        // A spoofed protocol mismatch must not abort the handshake...
        let spoof = b"\xff\xff\xff\xffinfoResponse\n\\protocol\\83\\version\\ET 2.60b";
        client.handle_oob(stranger, spoof, &mut events).unwrap();
        assert_eq!(client.state(), ConnectionState::Connecting);
        assert!(client.awaiting_server_info());
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            ClientEvent::Oob(OobPacket::InfoResponse(_))
        ));
        assert!(silent(&server), "no connect on a stranger's info");

        // ...while the real server's reply picks the profile and sends `connect`.
        events.clear();
        let info = "infoResponse\n\\protocol\\84\\version\\ET Legacy v2.83.2 linux-x86_64";
        let real = build_oob_print(info);
        let server_addr = server.local_addr();
        client.handle_oob(server_addr, &real, &mut events).unwrap();
        assert!(!client.awaiting_server_info());
        assert!(events.iter().any(|e| matches!(
            e,
            ClientEvent::ProfileDetected {
                profile: ProtocolProfile::EtLegacy,
                ..
            }
        )));
        let (pkt, _) = recv(&server).expect("connect");
        assert!(crate::oob::parse_connect_packet(&pkt).is_ok());
    }

    #[test]
    fn oob_disconnect_from_a_stranger_is_ignored() {
        let server = SocketAddr::from(([127, 0, 0, 1], 27960));
        let stranger = SocketAddr::from(([10, 6, 6, 6], 27960));
        let mut client = connected_client(server, ConnectionState::Active);
        // Outside the 3 s anti-spoof window a server disconnect would be honoured.
        client.last_packet_recv = Instant::now() - Duration::from_secs(10);
        let mut events = Vec::new();
        let pkt = b"\xff\xff\xff\xffdisconnect";
        client.handle_oob(stranger, pkt, &mut events).unwrap();
        assert_eq!(client.state(), ConnectionState::Active);
        assert_eq!(events, vec![ClientEvent::Oob(OobPacket::Disconnect(None))]);

        events.clear();
        client.handle_oob(server, pkt, &mut events).unwrap();
        assert_eq!(client.state(), ConnectionState::Disconnected);
    }

    #[test]
    fn sequenced_packets_from_a_stranger_are_ignored() {
        let server = SocketAddr::from(([127, 0, 0, 1], 27960));
        let stranger = SocketAddr::from(([10, 6, 6, 6], 27960));
        let mut client = connected_client(server, ConnectionState::Active);
        client.netchan = Some(Netchan::new_client(1));
        let stale = Instant::now() - Duration::from_secs(10);
        client.last_packet_recv = stale;
        let mut sv = Netchan::new(NetSource::Server, 0);
        let dgram = server_packet(&mut sv, 0, |w| {
            w.write_long(0).unwrap();
            w.write_byte(SvcOp::ServerCommand as u8).unwrap();
            w.write_long(1).unwrap();
            w.write_string("print \"spoofed\"").unwrap();
        });

        let mut events = Vec::new();
        client
            .handle_datagram(stranger, &dgram, &mut events)
            .unwrap();
        assert!(events.is_empty());
        assert_eq!(client.last_packet_recv, stale);
        assert_eq!(client.netchan().map(|c| c.incoming_sequence), Some(0));
        assert_eq!(client.server_command_sequence, 0);

        // The identical datagram from the server is accepted.
        client.handle_datagram(server, &dgram, &mut events).unwrap();
        assert_eq!(client.netchan().map(|c| c.incoming_sequence), Some(1));
        assert_eq!(client.server_command_sequence, 1);
        assert!(client.last_packet_recv > stale);
    }
}
