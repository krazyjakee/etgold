//! Public configuration, lifecycle state, diagnostics, and event types for
//! [`NetClient`](super::NetClient).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use etgold_cvar::{CvarRegistry, InfoString};
use serde::{Deserialize, Serialize};

use crate::agent::UserAgent;
use crate::clock::ServerClockConfig;
use crate::cvars::random_qport;
use crate::oob::{ChallengeResponse, OobPacket};
use crate::protocol::ProtocolProfile;
use crate::snapshot::{DownloadMessage, Gamestate, Snapshot};
use crate::transport::UdpTransportConfig;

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
/// [`NetClient::connection_interrupted`](super::NetClient::connection_interrupted) trips on
/// `CMD_BACKUP` rollover. Matches the classic `64 * 8 ms = 512 ms` window at `com_maxfps 125` so
/// high tick rates (`com_maxfps 250/333/0`, where 64 commands span only 64–256 ms) do not
/// false-trigger on normal RTT + `sv_fps 20`.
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
/// Upper bound on datagrams drained per [`NetClient::poll`](super::NetClient::poll) so a UDP flood
/// cannot starve the caller's frame (matches the `BrowserService::poll` budget).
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

/// Configuration for [`NetClient`](super::NetClient).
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
    /// supplying `sv_pure 1` pak checksums via
    /// [`NetClient::send_cp_from_vfs`](super::NetClient::send_cp_from_vfs)).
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
        let _ = userinfo.set("rate", "90000");
        let _ = userinfo.set("snaps", "40");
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

    /// Returns `true` if PunkBuster (`cl_punkbuster`) is enabled in [`Self::userinfo`].
    #[must_use]
    pub fn punkbuster_enabled(&self) -> bool {
        self.userinfo
            .get("cl_punkbuster")
            .is_some_and(|v| v.trim().parse::<i32>().unwrap_or(0) != 0)
    }

    /// Updates `cl_punkbuster` in [`Self::userinfo`] (`"1"` when enabled, `"0"` when disabled).
    pub fn set_punkbuster(&mut self, enabled: bool) {
        let _ = self
            .userinfo
            .set("cl_punkbuster", if enabled { "1" } else { "0" });
    }

    /// Propagates the `cl_punkbuster` cvar from `cvars` into [`Self::userinfo`].
    pub fn sync_punkbuster_from_cvars(&mut self, cvars: &CvarRegistry) {
        if let Some(enabled) = cvars.get_i32("cl_punkbuster").map(|v| v != 0) {
            self.set_punkbuster(enabled);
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

/// Events produced by [`NetClient::poll`](super::NetClient::poll).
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
