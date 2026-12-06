//! High-level Protocol 84 / ET:Legacy `NetClient` state machine, reliable command queue, and
//! redundant `clc_move` / `usercmd_t` packet builder (`client/cl_main.c`, `client/cl_input.c`).
//!
//! Connection lifecycle: `getchallenge` → `getinfo <challenge>` (user agent →
//! [`ProtocolProfile`] auto-detection) → `connect`, `cl_timeout`, Connection Interrupted, OOB
//! `disconnect` anti-spoof, `[err_*]` / `et://` prints, `reconnect`, `rcon`, `serverstatus`,
//! `ping`, `echo`. Server clock sync lives in [`ServerClock`].

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use etgold_cvar::{CvarRegistry, InfoString};
use etgold_vfs::Vfs;
use serde::{Deserialize, Serialize};
use tracing::{debug, warn};

use crate::address::{AddressFamily, ServerTarget, unspecified_bind_for};
use crate::agent::UserAgent;
use crate::clock::{ClockFrame, ServerClock, ServerClockConfig};
use crate::cvars::random_qport;
use crate::demo::{DemoRecorder, DemoStatus};
use crate::error::NetError;
use crate::msg::{MAX_MSGLEN, MsgWriter};
use crate::netchan::{MAX_PACKETLEN, Netchan};
use crate::netsim::PacketSimulator;
use crate::oob::{ChallengeResponse, OobPacket};
use crate::protocol::{
    CMD_BACKUP, CMD_MASK, MAX_RELIABLE_COMMANDS, PACKET_BACKUP, ProtocolProfile, UserCmd,
};
use crate::server_cmd::ServerCommandFilter;
use crate::snapshot::{DownloadMessage, Gamestate, Snapshot, SnapshotHistory};
use crate::transport::{UdpTransport, UdpTransportConfig};

mod handshake;
mod incoming;
mod packet;
mod query;
#[cfg(test)]
mod tests;

/// Default handshake retransmit interval matching id Tech 3 `RETRANSMIT_TIMEOUT` (3 seconds).
pub const DEFAULT_RETRANSMIT_INTERVAL: Duration = Duration::from_secs(3);
/// Default `cl_timeout` (200 seconds) while connecting, downloading, or loading a map.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(200);
/// Default `cl_activeTimeout` (10 seconds) without a server packet while actively in-game
/// (`ConnectionState::Active`) before dropping the connection.
pub const DEFAULT_ACTIVE_TIMEOUT: Duration = Duration::from_secs(10);
/// Duration without a valid sequenced server packet while `Active` before treating the
/// connection as interrupted (catches server hangs/restarts even during intermission or at
/// low frame rates before `CMD_BACKUP` rolls over).
pub const INTERRUPTED_SILENCE_THRESHOLD: Duration = Duration::from_secs(1);
/// Minimum unacknowledged `usercmd` lag (`cg_time - snap.ps.command_time`, ms) required before
/// [`NetClient::connection_interrupted`] trips on `CMD_BACKUP` rollover. Matches the classic
/// `64 * 8 ms = 512 ms` window at `com_maxfps 125` so high tick rates (`com_maxfps 250/333/0`,
/// where 64 commands span only 64–256 ms) do not false-trigger on normal RTT + `sv_fps 20`.
pub const INTERRUPTED_CMD_LAG_MS: i32 = 500;
/// Interval between neutral `MoveNoDelta` keepalive probe packets while the connection is
/// interrupted, testing whether the server is still reachable and ready to resume.
pub const INTERRUPTED_PROBE_INTERVAL: Duration = Duration::from_millis(500);
/// OOB `disconnect` packets are ignored if a sequenced packet arrived within this window
/// (`CL_DisconnectPacket` anti-spoof guard).
pub const DISCONNECT_SPOOF_WINDOW: Duration = Duration::from_secs(3);
/// `CL_Disconnect` writes the packet carrying the reliable `disconnect` this many times.
pub const DISCONNECT_PACKET_COUNT: usize = 3;
/// Consecutive over-timeout frames before dropping (`cl.timeoutcount > 5`).
pub const TIMEOUT_FRAME_COUNT: u32 = 5;
/// Reason reported when `cl_timeout` / `cl_activeTimeout` expires.
pub const TIMEOUT_MESSAGE: &str = "Lost connection to the server.";
/// Reason reported for a reason-less OOB `disconnect`.
pub const UNKNOWN_DISCONNECT_MESSAGE: &str = "Server disconnected for unknown reason";
/// Number of per-snapshot lagometer samples retained.
pub const SNAPSHOT_STATS_CAPACITY: usize = 128;
/// Ping value used when no matching outgoing packet exists (`cl.snap.ping = 999`).
pub const UNKNOWN_PING: i32 = 999;
/// Outstanding `ping` / `serverstatus` requests are forgotten after this long.
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(10);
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
    /// Drop an active in-game connection after this long without a server packet
    /// (`cl_activeTimeout`, default 10s). Capped by [`Self::timeout`].
    pub active_timeout: Duration,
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
            active_timeout: DEFAULT_ACTIVE_TIMEOUT,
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

/// Diagnostic snapshot captured when `Connection Interrupted` triggers so logs immediately show
/// whether the cause was packet silence, `CMD_BACKUP` rollover, antiwarp lag, or packet drops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InterruptionDiagnostics {
    /// Current client `cg_time` (ms).
    pub cg_time: i32,
    /// Sequence number of the latest valid snapshot.
    pub snap_message_num: i32,
    /// Delta reference sequence of the latest valid snapshot (`-1` if uncompressed).
    pub snap_delta_num: i32,
    /// Server time of the latest valid snapshot.
    pub snap_server_time: i32,
    /// Authoritative `ps.command_time` in the latest valid snapshot.
    pub ps_command_time: i32,
    /// `cg_time - ps_command_time` (ms).
    pub cmd_lag_ms: i32,
    /// `server_time` of the oldest command in the `CMD_BACKUP` ring.
    pub oldest_cmd_time: i32,
    /// `server_time` of the newest pushed command.
    pub newest_cmd_time: i32,
    /// Current monotonic `cl.cmdNumber`.
    pub cmd_number: i32,
    /// `ps.pm_type` in the latest valid snapshot.
    pub pm_type: i32,
    /// `ps.pm_flags` in the latest valid snapshot.
    pub pm_flags: i32,
    /// `ps.client_num` in the latest valid snapshot.
    pub client_num: i32,
    /// Elapsed wall-clock ms since the last valid sequenced server packet.
    pub since_last_pkt_ms: u64,
    /// Elapsed ms since the last outgoing client packet.
    pub since_last_send_ms: u64,
    /// Latest measured snapshot ping (`cl.snap.ping`), if available.
    pub ping_ms: Option<i32>,
    /// Packets dropped before the latest snapshot, if available.
    pub dropped_packets: Option<i32>,
    /// Whether the latest snapshot carried `SNAPFLAG_RATE_DELAYED`.
    pub rate_delayed: Option<bool>,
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
    /// World snapshot decoded (`svc_snapshot`), shared via [`Arc`] with `SnapshotHistory`.
    Snapshot(Arc<Snapshot>),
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

/// `challengeResponse` from an address other than the dialled one, awaiting confirmation.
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
    /// bytes the server keys `MSG_HashKey` / `SV_Netchan_Decode` on.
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

    /// Borrow the latest received [`Gamestate`], if any.
    #[must_use]
    pub fn gamestate(&self) -> Option<&Gamestate> {
        self.latest_gamestate.as_ref()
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

    /// Remove and return all buffered per-snapshot statistics (lagometer feed).
    pub fn drain_snapshot_stats(&mut self) -> Vec<SnapshotStats> {
        self.snapshot_stats.drain(..).collect()
    }

    /// Borrow the server clock.
    #[must_use]
    pub fn clock(&self) -> &ServerClock {
        &self.clock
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

    /// Effective server-packet silence timeout for the current [`ConnectionState`]:
    /// `min(cl_timeout, cl_activeTimeout)` once [`ConnectionState::Active`], or `cl_timeout`
    /// while still loading / downloading (`Connected` / `Primed`).
    #[must_use]
    pub fn effective_timeout(&self) -> Duration {
        if self.state == ConnectionState::Active {
            self.config.timeout.min(self.config.active_timeout)
        } else {
            self.config.timeout
        }
    }

    /// Elapsed wall-clock time since the last valid in-order packet arrived from the server.
    #[must_use]
    pub fn time_since_last_packet(&self) -> Duration {
        self.last_packet_recv.elapsed()
    }

    /// `true` while [`ConnectionState::Active`] and no valid sequenced packet has arrived from
    /// the server for at least [`INTERRUPTED_SILENCE_THRESHOLD`].
    #[must_use]
    pub fn is_server_unresponsive(&self) -> bool {
        self.state == ConnectionState::Active
            && self.last_packet_recv.elapsed() >= INTERRUPTED_SILENCE_THRESHOLD
    }

    /// Backdates the last valid server packet timestamp for deterministic integration tests
    /// verifying unresponsive-server timeout/freeze behavior without wall-clock sleeps.
    #[doc(hidden)]
    pub fn simulate_server_silence(&mut self, elapsed: Duration) {
        if let Some(earlier) = self.last_packet_recv.checked_sub(elapsed) {
            self.last_packet_recv = earlier;
        }
    }

    /// Remaining time before [`Self::effective_timeout`] drops the connection, or `None` when
    /// not connected (`< ConnectionState::Connected`).
    #[must_use]
    pub fn timeout_remaining(&self) -> Option<Duration> {
        if self.state < ConnectionState::Connected {
            return None;
        }
        Some(
            self.effective_timeout()
                .saturating_sub(self.last_packet_recv.elapsed()),
        )
    }

    /// `true` when the server has not acknowledged any of our last `CMD_BACKUP` usercmds
    /// (`CG_DrawDisconnect` phone-jack check) and `ps.command_time` is at least
    /// [`INTERRUPTED_CMD_LAG_MS`] behind `cg_time`. `cg_time` is the current cgame time
    /// (`cg.time`), used to ignore commands from before a `map_restart`.
    #[must_use]
    pub fn connection_interrupted(&self, cg_time: i32) -> bool {
        if self.state != ConnectionState::Active {
            return false;
        }
        let Some(snap) = self.snapshot_history.latest() else {
            return false;
        };
        if cg_time.wrapping_sub(snap.player_state.command_time) < INTERRUPTED_CMD_LAG_MS {
            return false;
        }
        let cmd_num = self.cmd_number - CMD_BACKUP as i32 + 1;
        if cmd_num <= 0 {
            return false;
        }
        let cmd = self.usercmds[(cmd_num as usize) & CMD_MASK];
        !(cmd.server_time <= snap.player_state.command_time || cmd.server_time > cg_time)
    }

    /// Snapshot of current clock / snapshot / usercmd timing for `Connection Interrupted` logs.
    #[must_use]
    pub fn interruption_diagnostics(&self, cg_time: i32) -> Option<InterruptionDiagnostics> {
        let snap = self.snapshot_history.latest()?;
        let oldest_num = (self.cmd_number - CMD_BACKUP as i32 + 1).max(1);
        let oldest_cmd_time = if self.cmd_number > 0 {
            self.usercmds[(oldest_num as usize) & CMD_MASK].server_time
        } else {
            0
        };
        let newest_cmd_time = if self.cmd_number > 0 {
            self.usercmds[(self.cmd_number as usize) & CMD_MASK].server_time
        } else {
            0
        };
        let stats = self.snapshot_stats.back();
        Some(InterruptionDiagnostics {
            cg_time,
            snap_message_num: snap.message_num,
            snap_delta_num: snap.delta_num,
            snap_server_time: snap.server_time,
            ps_command_time: snap.player_state.command_time,
            cmd_lag_ms: cg_time.wrapping_sub(snap.player_state.command_time),
            oldest_cmd_time,
            newest_cmd_time,
            cmd_number: self.cmd_number,
            pm_type: snap.player_state.pm_type,
            pm_flags: snap.player_state.pm_flags,
            client_num: snap.player_state.client_num,
            since_last_pkt_ms: u64::try_from(self.last_packet_recv.elapsed().as_millis())
                .unwrap_or(u64::MAX),
            since_last_send_ms: self.ms_since_last_send(),
            ping_ms: stats.map(|s| s.ping_ms),
            dropped_packets: stats.map(|s| s.dropped_packets),
            rate_delayed: stats.map(|s| s.rate_delayed),
        })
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
    /// is dropped, or the server keeps a ghost in the slot until `sv_timeout`.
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
    #[cfg(test)]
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
    /// must flow before the clock starts or the join hangs.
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
                        if self.state >= ConnectionState::Connected
                            && self.server_addr == Some(from)
                        {
                            warn!(%err, %from, len, "dropping bad server datagram");
                        } else {
                            debug!(%err, %from, len, "dropping bad datagram");
                        }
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
    /// [`Self::effective_timeout`] without a server packet.
    fn check_timeout(&mut self, events: &mut Vec<ClientEvent>) {
        if self.state >= ConnectionState::Connected
            && self.last_packet_recv.elapsed() > self.effective_timeout()
        {
            self.timeout_count += 1;
            if self.timeout_count > TIMEOUT_FRAME_COUNT {
                self.abort_connection(TIMEOUT_MESSAGE.to_owned(), events);
            }
        } else {
            self.timeout_count = 0;
        }
    }
    /// End the connection with a user-facing reason (`Com_Error(ERR_DROP)` / `CL_Disconnect`).
    fn abort_connection(&mut self, reason: String, events: &mut Vec<ClientEvent>) {
        warn!(%reason, "connection ended");
        self.server_message = Some(reason.clone());
        self.reset_session();
        events.push(ClientEvent::Disconnected(Some(reason)));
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
