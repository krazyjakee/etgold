//! Server browser backend: multi-master `getservers` / `getserversExt` queries, dual-stack
//! IPv4/IPv6 sockets (`net_enabled`), batched `getinfo` pings with `cl_maxPing` timeouts,
//! on-demand `getstatus` player lists, master block lists and LAN broadcast / IPv6 multicast
//! discovery.
//!
//! Mirrors ET:Legacy `CL_GlobalServers_f`, `CL_ServersResponsePacket`,
//! `CL_BlockedServersResponsePacket`, `CL_LocalServers_f`, the `cl_pinglist` ping queue and
//! `CL_ServerStatus_f` (`client/cl_main.c`).
//!
//! [`ServerBrowser`] is a sans-I/O state machine: feed it datagrams with
//! [`ServerBrowser::handle_packet`], advance it with [`ServerBrowser::poll`] and send what
//! [`ServerBrowser::take_outgoing`] returns. All timing uses caller-supplied [`Instant`]s, so it
//! is fully testable with a fake clock. [`BrowserService`] wraps it with real IPv4/IPv6 UDP
//! sockets and background master DNS resolution for a per-frame UI poll.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use etgold_cvar::{CvarError, CvarFlags, CvarRegistry, InfoString};
use serde::{Deserialize, Serialize};
use tracing::{debug, trace};

use crate::address::{PORT_SERVER, ServerTarget};
use crate::error::NetError;
use crate::oob::{
    ServerListKind, ServerStatus, build_get_blocked_servers, build_getinfo,
    build_getservers_ext_query, build_getservers_query, build_getstatus, is_oob_packet,
    parse_info_response, parse_server_list, parse_status_response,
};
use crate::protocol::PROTOCOL_VERSION;
use crate::transport::{UdpTransport, UdpTransportConfig};

/// Default master server port (`PORT_MASTER`).
pub const PORT_MASTER: u16 = 27950;
/// ET:Legacy master server (`MASTER_SERVER_NAME`, `com_masterServer`, `sv_master2`).
pub const MASTER_SERVER_NAME: &str = "master.etlegacy.com";
/// Original id Software master (`sv_master1` default).
pub const ID_MASTER_SERVER_NAME: &str = "etmaster.idsoftware.com";
/// Number of `sv_masterN` cvars (`MAX_MASTER_SERVERS`).
pub const MAX_MASTER_SERVERS: usize = 5;
/// `getserversExt` game name (`GAMENAME_STRING`).
pub const GAMENAME_STRING: &str = "et";
/// Default `cl_maxPing` in milliseconds.
pub const DEFAULT_MAX_PING_MS: u32 = 800;
/// Concurrent ping slots in ET:Legacy (`MAX_PINGREQUESTS`).
pub const MAX_PINGREQUESTS: usize = 16;
/// Number of consecutive server ports probed by LAN discovery (`27960..=27963`).
pub const NUM_LAN_PORTS: u16 = 4;
/// IPv6 LAN discovery multicast group (`NET_MULTICAST_IP6`).
pub const NET_MULTICAST_IP6: Ipv6Addr =
    Ipv6Addr::new(0xff04, 0, 0, 0, 0x696f, 0x7175, 0x616b, 0x6533);
/// Global (master list) rows kept per refresh (`MAX_GLOBAL_SERVERS`); also caps the master
/// block list.
pub const MAX_GLOBAL_SERVERS: usize = 4096;
/// LAN and manual rows kept per source (`MAX_OTHER_SERVERS`); also caps pending `getstatus`
/// requests.
pub const MAX_OTHER_SERVERS: usize = 2048;
/// Undrained [`BrowserEvent`]s kept before new ones are dropped.
const MAX_PENDING_EVENTS: usize = 4 * (MAX_GLOBAL_SERVERS + 2 * MAX_OTHER_SERVERS);
/// Unsent [`Datagram`]s kept before new ones are dropped.
const MAX_PENDING_DATAGRAMS: usize = 2 * (MAX_GLOBAL_SERVERS + 2 * MAX_OTHER_SERVERS);

/// `net_enabled` bit: IPv4 enabled.
pub const NET_ENABLEV4: i32 = 0x01;
/// `net_enabled` bit: IPv6 enabled.
pub const NET_ENABLEV6: i32 = 0x02;
/// `net_enabled` bit: IPv6 multicast LAN discovery disabled.
pub const NET_DISABLEMCAST: i32 = 0x08;

/// `cl_maxPing` cvar.
pub const CL_MAXPING: &str = "cl_maxPing";
/// `net_enabled` cvar.
pub const NET_ENABLED: &str = "net_enabled";
/// `com_masterServer` cvar (source of `getBlockedServers`).
pub const COM_MASTERSERVER: &str = "com_masterServer";

/// Tunables for [`ServerBrowser`] / [`BrowserService`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserConfig {
    /// Master address strings (`sv_master1..5`, `host[:port]`, default port [`PORT_MASTER`]).
    pub masters: Vec<String>,
    /// Master queried for `getBlockedServers` (`com_masterServer`), if any.
    pub block_list_master: Option<String>,
    /// Protocol number sent to masters.
    pub protocol: u32,
    /// `getserversExt` game name.
    pub game_name: String,
    /// Trailing master query keywords.
    pub keywords: String,
    /// IPv4 enabled (`net_enabled & 1`).
    pub ipv4: bool,
    /// IPv6 enabled (`net_enabled & 2`).
    pub ipv6: bool,
    /// IPv6 multicast LAN discovery enabled (`!(net_enabled & 8)`).
    pub multicast6: bool,
    /// Ping timeout (`cl_maxPing`, at least 100 ms).
    pub max_ping: Duration,
    /// Maximum `getinfo` pings in flight at once.
    pub max_in_flight: usize,
    /// Maximum new `getinfo` pings sent per [`ServerBrowser::poll`] (rate limit).
    pub max_pings_per_poll: usize,
    /// How long to wait for a master's `EOT` before giving up on it.
    pub master_timeout: Duration,
    /// `getstatus` timeout.
    pub status_timeout: Duration,
    /// First LAN discovery port.
    pub lan_base_port: u16,
    /// Number of LAN discovery ports.
    pub lan_port_count: u16,
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            masters: vec![
                ID_MASTER_SERVER_NAME.to_owned(),
                MASTER_SERVER_NAME.to_owned(),
            ],
            block_list_master: Some(MASTER_SERVER_NAME.to_owned()),
            protocol: PROTOCOL_VERSION,
            game_name: GAMENAME_STRING.to_owned(),
            keywords: "full empty".to_owned(),
            ipv4: true,
            ipv6: true,
            multicast6: true,
            max_ping: Duration::from_millis(u64::from(DEFAULT_MAX_PING_MS)),
            max_in_flight: 4 * MAX_PINGREQUESTS,
            max_pings_per_poll: 16,
            master_timeout: Duration::from_secs(3),
            status_timeout: Duration::from_secs(2),
            lan_base_port: PORT_SERVER,
            lan_port_count: NUM_LAN_PORTS,
        }
    }
}

/// Register `sv_master1..5`, `com_masterServer`, `cl_maxPing` and `net_enabled` with
/// ET:Legacy defaults (existing values are kept).
pub fn register_browser_cvars(cvars: &mut CvarRegistry) -> Result<(), CvarError> {
    cvars.register(
        COM_MASTERSERVER,
        MASTER_SERVER_NAME,
        CvarFlags::INIT | CvarFlags::PROTECTED,
    )?;
    let master = cvars
        .get_str(COM_MASTERSERVER)
        .unwrap_or(MASTER_SERVER_NAME)
        .to_owned();
    cvars.register("sv_master1", ID_MASTER_SERVER_NAME, CvarFlags::PROTECTED)?;
    cvars.register(
        "sv_master2",
        &master,
        CvarFlags::INIT | CvarFlags::PROTECTED,
    )?;
    for i in 3..=MAX_MASTER_SERVERS {
        cvars.register(
            &format!("sv_master{i}"),
            "",
            CvarFlags::ARCHIVE | CvarFlags::PROTECTED,
        )?;
    }
    cvars.register(
        CL_MAXPING,
        &DEFAULT_MAX_PING_MS.to_string(),
        CvarFlags::ARCHIVE_ND,
    )?;
    cvars.register(
        NET_ENABLED,
        "3",
        CvarFlags::LATCH.union(CvarFlags::ARCHIVE_ND),
    )?;
    Ok(())
}

impl BrowserConfig {
    /// Build a config from `sv_master1..5`, `com_masterServer`, `cl_maxPing` and `net_enabled`
    /// (missing cvars keep defaults).
    #[must_use]
    pub fn from_cvars(cvars: &CvarRegistry) -> Self {
        let mut cfg = Self::default();
        let masters: Vec<String> = (1..=MAX_MASTER_SERVERS)
            .filter_map(|i| cvars.get_str(&format!("sv_master{i}")))
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        if (1..=MAX_MASTER_SERVERS).any(|i| cvars.contains(&format!("sv_master{i}"))) {
            cfg.masters = masters;
        }
        if let Some(m) = cvars.get_str(COM_MASTERSERVER) {
            let m = m.trim();
            cfg.block_list_master = (!m.is_empty()).then(|| m.to_owned());
        }
        if let Some(ms) = cvars.get_i32(CL_MAXPING) {
            cfg.max_ping = Duration::from_millis(ms.max(100) as u64);
        }
        if let Some(bits) = cvars.get_i32(NET_ENABLED) {
            cfg.ipv4 = bits & NET_ENABLEV4 != 0;
            cfg.ipv6 = bits & NET_ENABLEV6 != 0;
            cfg.multicast6 = bits & NET_DISABLEMCAST == 0;
        }
        cfg
    }
}

/// Resolve a master address string (`host[:port]`, default port [`PORT_MASTER`]) to at most one
/// IPv4 and one IPv6 address, restricted to the enabled families. May block on DNS.
pub fn resolve_master(s: &str, ipv4: bool, ipv6: bool) -> Result<Vec<SocketAddr>, NetError> {
    let target = ServerTarget::parse(s)?;
    let port = target.port.filter(|&p| p != 0).unwrap_or(PORT_MASTER);
    let candidates: Vec<SocketAddr> = if let Ok(ip) = target.host.parse::<IpAddr>() {
        vec![SocketAddr::new(ip, port)]
    } else {
        (target.host.as_str(), port)
            .to_socket_addrs()
            .map_err(|err| NetError::BadAddress(format!("{}: {err}", target.host)))?
            .collect()
    };
    let candidates: Vec<SocketAddr> = candidates.into_iter().map(canonical).collect();
    let mut out = Vec::with_capacity(2);
    if ipv4 && let Some(a) = candidates.iter().find(|a| a.is_ipv4()) {
        out.push(*a);
    }
    if ipv6 && let Some(a) = candidates.iter().find(|a| a.is_ipv6()) {
        out.push(*a);
    }
    if out.is_empty() {
        return Err(NetError::BadAddress(format!("{s}: no usable address")));
    }
    Ok(out)
}

/// Where a browser row came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ServerSource {
    /// Master server list (`AS_GLOBAL`).
    Global,
    /// LAN broadcast / multicast reply (`AS_LOCAL`).
    Lan,
    /// Added explicitly (favorites, direct `ping`).
    Manual,
}

/// `getinfo` ping progress for a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PingState {
    /// Waiting for a free ping slot.
    Queued,
    /// `getinfo` sent at the given time.
    InFlight(Instant),
    /// `infoResponse` received after `ping_ms`.
    Replied(u32),
    /// No reply within `cl_maxPing`.
    TimedOut,
    /// Not pinged (blocked by the master).
    Skipped,
}

/// One server row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserServer {
    /// Server address.
    pub address: SocketAddr,
    /// Row origin.
    pub source: ServerSource,
    /// Latest `infoResponse` key/values.
    pub info: Option<InfoString>,
    /// Ping progress.
    pub ping: PingState,
    /// Listed by the master's `getBlockedServersResponse`.
    pub blocked: bool,
    /// Latest `statusResponse` (player list), if requested.
    pub status: Option<ServerStatus>,
}

impl BrowserServer {
    /// Measured ping, if the server replied.
    #[must_use]
    pub fn ping_ms(&self) -> Option<u32> {
        match self.ping {
            PingState::Replied(ms) => Some(ms),
            _ => None,
        }
    }

    /// `true` once the ping has either replied, timed out or been skipped.
    #[must_use]
    pub fn ping_finished(&self) -> bool {
        matches!(
            self.ping,
            PingState::Replied(_) | PingState::TimedOut | PingState::Skipped
        )
    }
}

/// Outgoing datagram produced by [`ServerBrowser`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Datagram {
    /// Destination (unicast, IPv4 broadcast or IPv6 multicast).
    pub to: SocketAddr,
    /// OOB payload.
    pub payload: Vec<u8>,
}

/// Incremental browser notification for streaming rows into the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowserEvent {
    /// A new address entered the list (from a master, LAN or [`ServerBrowser::add_server`]).
    ServerAdded(SocketAddr),
    /// `infoResponse` received; the row now has `info` and a ping.
    ServerInfo {
        /// Server address.
        address: SocketAddr,
        /// Measured ping in milliseconds.
        ping_ms: u32,
    },
    /// No `infoResponse` within `cl_maxPing`.
    PingTimedOut(SocketAddr),
    /// The master block list flagged this server.
    ServerBlocked(SocketAddr),
    /// `statusResponse` received (also stored on the row).
    Status(ServerStatus),
    /// No `statusResponse` within the status timeout.
    StatusTimedOut(SocketAddr),
    /// A master finished (EOT seen or timeout).
    MasterFinished {
        /// Master address.
        master: SocketAddr,
        /// Addresses received from it (before de-duplication).
        servers: usize,
        /// `true` if no `EOT` arrived before the timeout.
        timed_out: bool,
    },
    /// All masters finished and every queued ping completed.
    RefreshComplete,
}

/// One master's outstanding list streams. An IPv4 master in dual-stack mode answers both a
/// `getservers` and a `getserversExt … ipv6` query, each terminated by its own `EOT`.
#[derive(Debug, Clone)]
struct MasterQuery {
    addr: SocketAddr,
    sent_at: Instant,
    received: usize,
    /// `getserversResponse` stream still open (queried, no `EOT` yet).
    standard_pending: bool,
    /// `getserversExtResponse` stream still open.
    extended_pending: bool,
}

impl MasterQuery {
    fn done(&self) -> bool {
        !self.standard_pending && !self.extended_pending
    }

    fn stream_pending(&mut self, kind: ServerListKind) -> Option<&mut bool> {
        match kind {
            ServerListKind::Standard => Some(&mut self.standard_pending),
            ServerListKind::Extended => Some(&mut self.extended_pending),
            ServerListKind::Blocked => None,
        }
    }
}

fn source_slot(source: ServerSource) -> usize {
    match source {
        ServerSource::Global => 0,
        ServerSource::Lan => 1,
        ServerSource::Manual => 2,
    }
}

fn source_cap(source: ServerSource) -> usize {
    match source {
        ServerSource::Global => MAX_GLOBAL_SERVERS,
        ServerSource::Lan | ServerSource::Manual => MAX_OTHER_SERVERS,
    }
}

/// Pushes `item` unless `queue` already holds `cap` undrained entries.
fn push_capped<T>(queue: &mut Vec<T>, item: T, cap: usize) {
    if queue.len() < cap {
        queue.push(item);
    } else {
        trace!(cap, "browser queue full; dropping entry");
    }
}

fn new_challenge() -> String {
    format!("{:08x}", crate::entropy::random_u32())
}

/// Sans-I/O server browser state machine.
#[derive(Debug, Clone)]
pub struct ServerBrowser {
    config: BrowserConfig,
    servers: Vec<BrowserServer>,
    index: HashMap<SocketAddr, usize>,
    /// Rows per [`ServerSource`] (indexed by `source_slot`).
    source_counts: [usize; 3],
    /// Random challenge sent with `getinfo` / `getstatus` and required in the replies.
    challenge: String,
    outgoing: Vec<Datagram>,
    events: Vec<BrowserEvent>,
    masters: Vec<MasterQuery>,
    block_master: Option<(SocketAddr, Instant)>,
    blocked: HashSet<SocketAddr>,
    ping_queue: VecDeque<SocketAddr>,
    in_flight: usize,
    status_pending: HashMap<SocketAddr, Instant>,
    lan_sent_at: Option<Instant>,
    refreshing: bool,
}

impl ServerBrowser {
    /// Create an empty browser.
    #[must_use]
    pub fn new(config: BrowserConfig) -> Self {
        Self {
            config,
            servers: Vec::new(),
            index: HashMap::new(),
            source_counts: [0; 3],
            challenge: new_challenge(),
            outgoing: Vec::new(),
            events: Vec::new(),
            masters: Vec::new(),
            block_master: None,
            blocked: HashSet::new(),
            ping_queue: VecDeque::new(),
            in_flight: 0,
            status_pending: HashMap::new(),
            lan_sent_at: None,
            refreshing: false,
        }
    }

    /// Current configuration.
    #[must_use]
    pub fn config(&self) -> &BrowserConfig {
        &self.config
    }

    /// Mutable configuration (takes effect on the next refresh / poll).
    pub fn config_mut(&mut self) -> &mut BrowserConfig {
        &mut self.config
    }

    /// Challenge sent with `getinfo` / `getstatus`; replies must echo it as `\challenge\`.
    #[must_use]
    pub fn challenge(&self) -> &str {
        &self.challenge
    }

    /// All rows in discovery order.
    #[must_use]
    pub fn servers(&self) -> &[BrowserServer] {
        &self.servers
    }

    /// Row for `addr`, if known.
    #[must_use]
    pub fn server(&self, addr: SocketAddr) -> Option<&BrowserServer> {
        self.index.get(&canonical(addr)).map(|&i| &self.servers[i])
    }

    /// `true` while masters, LAN replies or pings are outstanding.
    #[must_use]
    pub fn is_refreshing(&self) -> bool {
        self.refreshing
    }

    /// Number of pings queued or in flight.
    #[must_use]
    pub fn pending_pings(&self) -> usize {
        self.ping_queue.len() + self.in_flight
    }

    /// Drop every row and outstanding query.
    pub fn clear(&mut self) {
        let config = std::mem::take(&mut self.config);
        *self = Self::new(config);
    }

    /// Start a global refresh against resolved master addresses (`globalservers 0`): drops all
    /// [`ServerSource::Global`] rows, sends `getservers` to IPv4 masters, `getserversExt` to IPv6
    /// masters (and additionally `getserversExt … ipv6` to IPv4 masters when IPv6 is enabled, so
    /// IPv6-only servers are listed even when a master has no IPv6 address), and
    /// `getBlockedServers` to `block_list_master`. A master is finished once every queried
    /// list stream ended with `EOT` (or timed out); later lists from it are ignored.
    pub fn refresh_global(
        &mut self,
        masters: &[SocketAddr],
        block_list_master: Option<SocketAddr>,
        now: Instant,
    ) {
        self.retain_rows(|s| s.source != ServerSource::Global);
        self.masters.clear();
        self.blocked.clear();

        let cfg = &self.config;
        let mut seen = HashSet::new();
        for master in masters.iter().copied().map(canonical) {
            if !seen.insert(master) || !self.family_enabled(&master) {
                continue;
            }
            let mut queries = Vec::with_capacity(2);
            let (mut standard_pending, mut extended_pending) = (false, false);
            if master.is_ipv4() {
                queries.push(build_getservers_query(cfg.protocol, &cfg.keywords));
                standard_pending = true;
                if cfg.ipv6 {
                    queries.push(build_getservers_ext_query(
                        &cfg.game_name,
                        cfg.protocol,
                        true,
                        &cfg.keywords,
                    ));
                    extended_pending = true;
                }
            } else {
                // `CL_GlobalServers_f`: both families unless IPv4 is disabled.
                queries.push(build_getservers_ext_query(
                    &cfg.game_name,
                    cfg.protocol,
                    !cfg.ipv4,
                    &cfg.keywords,
                ));
                extended_pending = true;
            }
            for payload in queries {
                push_capped(
                    &mut self.outgoing,
                    Datagram {
                        to: master,
                        payload,
                    },
                    MAX_PENDING_DATAGRAMS,
                );
            }
            self.masters.push(MasterQuery {
                addr: master,
                sent_at: now,
                received: 0,
                standard_pending,
                extended_pending,
            });
        }

        self.block_master = None;
        if let Some(m) = block_list_master
            .map(canonical)
            .filter(|m| self.family_enabled(m))
        {
            push_capped(
                &mut self.outgoing,
                Datagram {
                    to: m,
                    payload: build_get_blocked_servers(self.config.protocol),
                },
                MAX_PENDING_DATAGRAMS,
            );
            self.block_master = Some((m, now));
        }
        self.refreshing = true;
    }

    /// Start LAN discovery (`localservers`): drops all [`ServerSource::Lan`] rows and sends
    /// `getinfo <challenge>` twice to every LAN port by IPv4 broadcast and IPv6 multicast.
    pub fn refresh_lan(&mut self, now: Instant) {
        self.retain_rows(|s| s.source != ServerSource::Lan);
        let query = self.getinfo_query();
        let cfg = &self.config;
        for _ in 0..2 {
            for port in (0..cfg.lan_port_count).map(|j| cfg.lan_base_port.wrapping_add(j)) {
                if cfg.ipv4 {
                    push_capped(
                        &mut self.outgoing,
                        Datagram {
                            to: SocketAddr::from(([255, 255, 255, 255], port)),
                            payload: query.clone(),
                        },
                        MAX_PENDING_DATAGRAMS,
                    );
                }
                if cfg.ipv6 && cfg.multicast6 {
                    push_capped(
                        &mut self.outgoing,
                        Datagram {
                            to: SocketAddr::V6(SocketAddrV6::new(NET_MULTICAST_IP6, port, 0, 0)),
                            payload: query.clone(),
                        },
                        MAX_PENDING_DATAGRAMS,
                    );
                }
            }
        }
        self.lan_sent_at = Some(now);
        self.refreshing = true;
    }

    /// Add (and ping) a server explicitly, e.g. a favorite. Returns `false` if already listed.
    pub fn add_server(&mut self, addr: SocketAddr, source: ServerSource) -> bool {
        self.insert(canonical(addr), source)
    }

    /// Re-ping an existing row (or add it as [`ServerSource::Manual`]). Blocked rows and rows
    /// of a disabled address family stay [`PingState::Skipped`].
    pub fn ping_server(&mut self, addr: SocketAddr) {
        let addr = canonical(addr);
        if !self.insert(addr, ServerSource::Manual)
            && self.family_enabled(&addr)
            && let Some(&i) = self.index.get(&addr)
            && !self.servers[i].blocked
            && self.servers[i].ping_finished()
        {
            self.servers[i].ping = PingState::Queued;
            self.ping_queue.push_back(addr);
            self.refreshing = true;
        }
    }

    /// Send `getstatus` for the player list (`serverstatus`, server info panel).
    pub fn request_status(&mut self, addr: SocketAddr, now: Instant) {
        let addr = canonical(addr);
        if !self.family_enabled(&addr) {
            return;
        }
        if !self.status_pending.contains_key(&addr)
            && self.status_pending.len() >= MAX_OTHER_SERVERS
        {
            trace!(%addr, "too many pending getstatus requests");
            return;
        }
        push_capped(
            &mut self.outgoing,
            Datagram {
                to: addr,
                payload: build_getstatus(Some(&self.challenge)),
            },
            MAX_PENDING_DATAGRAMS,
        );
        self.status_pending.insert(addr, now);
    }

    /// Feed a received datagram. Returns `true` if it was a browser packet that was consumed.
    pub fn handle_packet(&mut self, from: SocketAddr, data: &[u8], now: Instant) -> bool {
        if !is_oob_packet(data) {
            return false;
        }
        let from = canonical(from);
        let body = &data[4..];
        if body.starts_with(b"getserversResponse")
            || body.starts_with(b"getserversExtResponse")
            || body.starts_with(b"getBlockedServersResponse")
        {
            self.handle_server_list(from, data);
            return true;
        }
        if starts_with_token_ci(body, b"infoResponse") {
            return self.handle_info(from, data, now);
        }
        if starts_with_token_ci(body, b"statusResponse") {
            return self.handle_status(from, data, now);
        }
        false
    }

    /// Advance timeouts and send queued pings (rate limited). Call once per frame.
    pub fn poll(&mut self, now: Instant) {
        // Ping timeouts (`CL_GetPing`: `cl_maxPing`, clamped to >= 100 ms).
        let max_ping = self.config.max_ping.max(Duration::from_millis(100));
        if self.in_flight > 0 {
            for s in &mut self.servers {
                if let PingState::InFlight(sent) = s.ping
                    && now.saturating_duration_since(sent) >= max_ping
                {
                    s.ping = PingState::TimedOut;
                    self.in_flight -= 1;
                    push_capped(
                        &mut self.events,
                        BrowserEvent::PingTimedOut(s.address),
                        MAX_PENDING_EVENTS,
                    );
                    if self.in_flight == 0 {
                        break;
                    }
                }
            }
        }

        // Master timeouts.
        for m in &mut self.masters {
            if !m.done() && now.saturating_duration_since(m.sent_at) >= self.config.master_timeout {
                m.standard_pending = false;
                m.extended_pending = false;
                push_capped(
                    &mut self.events,
                    BrowserEvent::MasterFinished {
                        master: m.addr,
                        servers: m.received,
                        timed_out: true,
                    },
                    MAX_PENDING_EVENTS,
                );
            }
        }
        if let Some((_, sent)) = self.block_master
            && now.saturating_duration_since(sent) >= self.config.master_timeout
        {
            self.block_master = None;
        }
        if let Some(sent) = self.lan_sent_at
            && now.saturating_duration_since(sent) >= max_ping
        {
            self.lan_sent_at = None;
        }

        // Status timeouts.
        if !self.status_pending.is_empty() {
            let status_timeout = self.config.status_timeout;
            let mut expired = Vec::new();
            self.status_pending.retain(|&addr, &mut sent| {
                let keep = now.saturating_duration_since(sent) < status_timeout;
                if !keep {
                    expired.push(addr);
                }
                keep
            });
            for addr in expired {
                push_capped(
                    &mut self.events,
                    BrowserEvent::StatusTimedOut(addr),
                    MAX_PENDING_EVENTS,
                );
            }
        }

        // Fill free ping slots.
        let mut budget = self.config.max_pings_per_poll;
        let query = self.getinfo_query();
        while budget > 0 && self.in_flight < self.config.max_in_flight.max(1) {
            let Some(addr) = self.ping_queue.pop_front() else {
                break;
            };
            let Some(&i) = self.index.get(&addr) else {
                continue;
            };
            let sendable = self.family_enabled(&addr);
            let row = &mut self.servers[i];
            if row.ping != PingState::Queued {
                continue;
            }
            if row.blocked || !sendable {
                row.ping = PingState::Skipped;
                continue;
            }
            row.ping = PingState::InFlight(now);
            self.in_flight += 1;
            budget -= 1;
            push_capped(
                &mut self.outgoing,
                Datagram {
                    to: addr,
                    payload: query.clone(),
                },
                MAX_PENDING_DATAGRAMS,
            );
        }

        if self.refreshing
            && self.masters.iter().all(MasterQuery::done)
            && self.lan_sent_at.is_none()
            && self.pending_pings() == 0
        {
            self.refreshing = false;
            // Finished refresh: later master lists are unsolicited.
            self.masters.clear();
            push_capped(
                &mut self.events,
                BrowserEvent::RefreshComplete,
                MAX_PENDING_EVENTS,
            );
        }
    }

    /// Take the datagrams to send.
    pub fn take_outgoing(&mut self) -> Vec<Datagram> {
        std::mem::take(&mut self.outgoing)
    }

    /// Take accumulated events.
    pub fn take_events(&mut self) -> Vec<BrowserEvent> {
        std::mem::take(&mut self.events)
    }

    /// `getinfo <challenge>` OOB query.
    fn getinfo_query(&self) -> Vec<u8> {
        build_getinfo(Some(&self.challenge))
    }

    /// The reply echoes this browser's challenge (`\challenge\` info key).
    fn challenge_matches(&self, info: &InfoString) -> bool {
        info.get("challenge") == Some(self.challenge.as_str())
    }

    fn family_enabled(&self, addr: &SocketAddr) -> bool {
        if addr.is_ipv4() {
            self.config.ipv4
        } else {
            self.config.ipv6
        }
    }

    fn retain_rows(&mut self, keep: impl Fn(&BrowserServer) -> bool) {
        let mut in_flight = 0;
        self.servers.retain(keep);
        self.index.clear();
        self.source_counts = [0; 3];
        for (i, s) in self.servers.iter().enumerate() {
            self.index.insert(s.address, i);
            self.source_counts[source_slot(s.source)] += 1;
            if matches!(s.ping, PingState::InFlight(_)) {
                in_flight += 1;
            }
        }
        self.in_flight = in_flight;
        let index = &self.index;
        self.ping_queue.retain(|a| index.contains_key(a));
    }

    fn insert(&mut self, addr: SocketAddr, source: ServerSource) -> bool {
        if addr.port() == 0 || addr.ip().is_unspecified() {
            return false;
        }
        if let Some(&i) = self.index.get(&addr) {
            // A server previously pinged manually (e.g. from Favourites/Recent) that is also
            // reported by a master server or LAN scan belongs to that discovered source too.
            if source != ServerSource::Manual && self.servers[i].source == ServerSource::Manual {
                let old_slot = source_slot(ServerSource::Manual);
                let new_slot = source_slot(source);
                if self.source_counts[new_slot] < source_cap(source) {
                    self.source_counts[old_slot] = self.source_counts[old_slot].saturating_sub(1);
                    self.source_counts[new_slot] += 1;
                    self.servers[i].source = source;
                    if !self.servers[i].blocked
                        && self.family_enabled(&addr)
                        && self.servers[i].ping_finished()
                    {
                        self.servers[i].ping = PingState::Queued;
                        self.ping_queue.push_back(addr);
                        self.refreshing = true;
                    }
                }
            }
            return false;
        }
        let slot = source_slot(source);
        if self.source_counts[slot] >= source_cap(source) {
            trace!(%addr, ?source, "server list full; dropping row");
            return false;
        }
        self.source_counts[slot] += 1;
        let blocked = self.blocked.contains(&addr);
        let pingable = !blocked && self.family_enabled(&addr);
        self.index.insert(addr, self.servers.len());
        self.servers.push(BrowserServer {
            address: addr,
            source,
            info: None,
            ping: if pingable {
                PingState::Queued
            } else {
                PingState::Skipped
            },
            blocked,
            status: None,
        });
        if pingable {
            self.ping_queue.push_back(addr);
        }
        push_capped(
            &mut self.events,
            BrowserEvent::ServerAdded(addr),
            MAX_PENDING_EVENTS,
        );
        self.refreshing = true;
        true
    }

    fn handle_server_list(&mut self, from: SocketAddr, data: &[u8]) {
        let list = match parse_server_list(data) {
            Ok(list) => list,
            Err(err) => {
                debug!(%from, %err, "malformed master list");
                return;
            }
        };
        if list.kind == ServerListKind::Blocked {
            // `CL_BlockedServersResponsePacket`: only from the queried master, while fresh.
            if self.block_master.map(|(m, _)| m) != Some(from) {
                trace!(%from, "ignoring unsolicited block list");
                return;
            }
            for addr in list.servers.into_iter().map(canonical) {
                if self.blocked.len() >= MAX_GLOBAL_SERVERS && !self.blocked.contains(&addr) {
                    trace!(%from, "block list full");
                    break;
                }
                self.blocked.insert(addr);
                if let Some(&i) = self.index.get(&addr) {
                    let row = &mut self.servers[i];
                    if !row.blocked {
                        row.blocked = true;
                        if row.ping == PingState::Queued {
                            row.ping = PingState::Skipped;
                        }
                        push_capped(
                            &mut self.events,
                            BrowserEvent::ServerBlocked(addr),
                            MAX_PENDING_EVENTS,
                        );
                    }
                }
            }
            if list.complete {
                self.block_master = None;
            }
            return;
        }

        let Some(m) = self.masters.iter_mut().find(|m| m.addr == from) else {
            trace!(%from, "ignoring server list from an unqueried address");
            return;
        };
        // Only a stream this master was asked for and that has not seen its `EOT` (or timed
        // out) is accepted; anything later is a duplicate or spoofed datagram.
        let Some(pending) = m.stream_pending(list.kind).filter(|open| **open) else {
            trace!(%from, kind = ?list.kind, "ignoring server list for a finished stream");
            return;
        };
        if list.complete {
            *pending = false;
        }
        m.received = m.received.saturating_add(list.servers.len());
        let finished = (list.complete && m.done()).then_some((m.addr, m.received));
        for addr in list.servers {
            self.insert(canonical(addr), ServerSource::Global);
        }
        if let Some((master, servers)) = finished {
            push_capped(
                &mut self.events,
                BrowserEvent::MasterFinished {
                    master,
                    servers,
                    timed_out: false,
                },
                MAX_PENDING_EVENTS,
            );
        }
    }

    fn handle_info(&mut self, from: SocketAddr, data: &[u8], now: Instant) -> bool {
        // Parse and authenticate before touching any state (`CL_ServerInfoPacket`).
        let info = match parse_info_response(data, from, 0) {
            Ok(info) => info.info,
            Err(err) => {
                debug!(%from, %err, "malformed infoResponse");
                return false;
            }
        };
        if !self.challenge_matches(&info) {
            trace!(%from, "infoResponse with a wrong challenge");
            return false;
        }
        let row = match self.index.get(&from).copied() {
            Some(i) => i,
            None => {
                // Unsolicited replies only count during a LAN scan, and never for blocked
                // servers or a disabled address family.
                if self.lan_sent_at.is_none()
                    || self.blocked.contains(&from)
                    || !self.family_enabled(&from)
                    || !self.insert(from, ServerSource::Lan)
                {
                    return false;
                }
                let i = self.index[&from];
                self.ping_queue.retain(|a| *a != from);
                self.servers[i].ping = PingState::InFlight(self.lan_sent_at.unwrap_or(now));
                self.in_flight += 1;
                i
            }
        };
        // Only an outstanding `getinfo` is answered; late, duplicate or unsolicited replies
        // for queued / finished / skipped rows are ignored.
        let PingState::InFlight(sent) = self.servers[row].ping else {
            trace!(%from, "ignoring infoResponse without a ping in flight");
            return false;
        };
        self.in_flight -= 1;
        let s = &mut self.servers[row];
        if s.blocked {
            // Blocked after the ping went out: complete the slot, keep no info.
            s.ping = PingState::Skipped;
            return true;
        }
        let ping_ms = elapsed_ms(sent, now);
        s.info = Some(info);
        s.ping = PingState::Replied(ping_ms);
        push_capped(
            &mut self.events,
            BrowserEvent::ServerInfo {
                address: from,
                ping_ms,
            },
            MAX_PENDING_EVENTS,
        );
        true
    }

    fn handle_status(&mut self, from: SocketAddr, data: &[u8], now: Instant) -> bool {
        let Some(&sent) = self.status_pending.get(&from) else {
            return false;
        };
        let ping_ms = elapsed_ms(sent, now);
        let status = match parse_status_response(data, from, ping_ms) {
            Ok(status) => status,
            Err(err) => {
                debug!(%from, %err, "malformed statusResponse");
                return false;
            }
        };
        if !self.challenge_matches(&status.info) {
            trace!(%from, "statusResponse with a wrong challenge");
            return false;
        }
        self.status_pending.remove(&from);
        if let Some(&i) = self.index.get(&from) {
            self.servers[i].status = Some(status.clone());
        }
        push_capped(
            &mut self.events,
            BrowserEvent::Status(status),
            MAX_PENDING_EVENTS,
        );
        true
    }
}

impl Default for ServerBrowser {
    fn default() -> Self {
        Self::new(BrowserConfig::default())
    }
}

/// Map IPv4-mapped IPv6 addresses (`::ffff:a.b.c.d`) back to IPv4 so dual-stack replies
/// de-duplicate against master entries.
#[must_use]
pub fn canonical(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(IpAddr::V4(v4), v6.port()),
            None => SocketAddr::V6(SocketAddrV6::new(*v6.ip(), v6.port(), 0, v6.scope_id())),
        },
        v4 @ SocketAddr::V4(_) => v4,
    }
}

fn elapsed_ms(sent: Instant, now: Instant) -> u32 {
    u32::try_from(now.saturating_duration_since(sent).as_millis()).unwrap_or(u32::MAX)
}

/// `prefix` (ASCII case-insensitive) followed by the end of the packet or a line / token
/// delimiter, so `infoResponseX` does not match `infoResponse`.
fn starts_with_token_ci(body: &[u8], prefix: &[u8]) -> bool {
    body.len() >= prefix.len()
        && body[..prefix.len()].eq_ignore_ascii_case(prefix)
        && body
            .get(prefix.len())
            .is_none_or(|&b| matches!(b, b'\n' | b'\r' | b'\0' | b' ' | b'\t'))
}

type Resolved = (Vec<SocketAddr>, Option<SocketAddr>);

/// [`ServerBrowser`] driven by real non-blocking IPv4/IPv6 UDP sockets (`net_enabled`), with
/// master DNS resolution on a background thread. Call [`BrowserService::poll`] once per frame.
#[derive(Debug)]
pub struct BrowserService {
    browser: ServerBrowser,
    v4: Option<UdpTransport>,
    v6: Option<UdpTransport>,
    resolving: Option<Receiver<Resolved>>,
    recv_buf: Vec<u8>,
}

impl BrowserService {
    /// Bind an ephemeral socket for each enabled family (IPv4 with `SO_BROADCAST`, IPv6 with
    /// `IPV6_V6ONLY`). A family whose bind fails is disabled (IPv6 is commonly unavailable);
    /// fails only if no socket could be bound.
    pub fn new(mut config: BrowserConfig) -> Result<Self, NetError> {
        let mut last_err = None;
        let v4 = if config.ipv4 {
            match UdpTransport::bind(
                SocketAddr::from(([0, 0, 0, 0], 0)),
                UdpTransportConfig::default(),
            ) {
                Ok(t) => {
                    let _ = t.as_std().set_broadcast(true);
                    Some(t)
                }
                Err(err) => {
                    last_err = Some(err);
                    None
                }
            }
        } else {
            None
        };
        let v6 = if config.ipv6 {
            match UdpTransport::bind(
                SocketAddr::from(([0u16; 8], 0)),
                UdpTransportConfig {
                    only_v6: Some(true),
                    ..UdpTransportConfig::default()
                },
            ) {
                Ok(t) => Some(t),
                Err(err) => {
                    debug!(%err, "IPv6 browser socket unavailable");
                    last_err = Some(err);
                    None
                }
            }
        } else {
            None
        };
        if v4.is_none() && v6.is_none() {
            return Err(last_err.unwrap_or_else(|| {
                NetError::Command("net_enabled disables both IPv4 and IPv6".to_owned())
            }));
        }
        config.ipv4 = v4.is_some();
        config.ipv6 = v6.is_some();
        Ok(Self {
            browser: ServerBrowser::new(config),
            v4,
            v6,
            resolving: None,
            recv_buf: vec![0u8; 16 * 1024],
        })
    }

    /// Borrow the browser state (rows, config).
    #[must_use]
    pub fn browser(&self) -> &ServerBrowser {
        &self.browser
    }

    /// Mutable browser access (manual rows, config tweaks).
    pub fn browser_mut(&mut self) -> &mut ServerBrowser {
        &mut self.browser
    }

    /// Replaces the browser configuration (e.g. re-read from the cvars before a refresh). An
    /// address family whose socket was not bound stays disabled (`net_enabled` is latched).
    pub fn set_config(&mut self, mut config: BrowserConfig) {
        config.ipv4 &= self.v4.is_some();
        config.ipv6 &= self.v6.is_some();
        *self.browser.config_mut() = config;
    }

    /// `true` while master DNS resolution or any browser query is outstanding.
    #[must_use]
    pub fn is_refreshing(&self) -> bool {
        self.resolving.is_some() || self.browser.is_refreshing()
    }

    /// Resolve the configured masters in the background, then query them on a later
    /// [`BrowserService::poll`]. Ignored while a resolution is already running.
    pub fn refresh_global(&mut self) {
        if self.resolving.is_some() {
            trace!("master resolution already in progress");
            return;
        }
        let cfg = self.browser.config().clone();
        let (tx, rx) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("etgold-master-resolve".to_owned())
            .spawn(move || {
                let mut masters = Vec::new();
                for m in &cfg.masters {
                    match resolve_master(m, cfg.ipv4, cfg.ipv6) {
                        Ok(addrs) => masters.extend(addrs),
                        Err(err) => debug!(master = %m, %err, "master unresolvable"),
                    }
                }
                let block = cfg.block_list_master.as_deref().and_then(|m| {
                    resolve_master(m, cfg.ipv4, cfg.ipv6)
                        .ok()
                        .and_then(|a| a.into_iter().next())
                });
                let _ = tx.send((masters, block));
            });
        match spawned {
            Ok(_) => self.resolving = Some(rx),
            Err(err) => debug!(%err, "failed to spawn master resolver"),
        }
    }

    /// Start LAN discovery.
    pub fn refresh_lan(&mut self, now: Instant) {
        self.browser.refresh_lan(now);
        self.flush();
    }

    /// Request a `getstatus` player list.
    pub fn request_status(&mut self, addr: SocketAddr, now: Instant) {
        self.browser.request_status(addr, now);
        self.flush();
    }

    /// Receive pending datagrams, advance timeouts, send queued pings and return new events.
    pub fn poll(&mut self, now: Instant) -> Vec<BrowserEvent> {
        match self.resolving.as_ref().map(Receiver::try_recv) {
            Some(Ok((masters, block))) => {
                self.resolving = None;
                self.browser.refresh_global(&masters, block, now);
            }
            Some(Err(TryRecvError::Disconnected)) => self.resolving = None,
            Some(Err(TryRecvError::Empty)) | None => {}
        }

        for sock in [self.v4.as_ref(), self.v6.as_ref()].into_iter().flatten() {
            // Bounded drain so a flood cannot stall the frame.
            for _ in 0..1024 {
                match sock.try_recv_from(&mut self.recv_buf) {
                    Ok(Some((n, from))) => {
                        self.browser.handle_packet(from, &self.recv_buf[..n], now);
                    }
                    Ok(None) => break,
                    Err(err) => {
                        // e.g. ICMP port unreachable surfaced as ECONNRESET on Windows.
                        trace!(%err, "browser recv error");
                        break;
                    }
                }
            }
        }

        self.browser.poll(now);
        self.flush();
        self.browser.take_events()
    }

    fn flush(&mut self) {
        for d in self.browser.take_outgoing() {
            let sock = if d.to.is_ipv4() {
                self.v4.as_ref()
            } else {
                self.v6.as_ref()
            };
            if let Some(sock) = sock
                && let Err(err) = sock.send_to(&d.payload, d.to)
            {
                trace!(to = %d.to, %err, "browser send failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v4(a: [u8; 4], port: u16) -> SocketAddr {
        SocketAddr::from((a, port))
    }

    fn master_list(header: &str, v4s: &[SocketAddr], v6s: &[SocketAddr], eot: bool) -> Vec<u8> {
        let mut pkt = b"\xff\xff\xff\xff".to_vec();
        pkt.extend_from_slice(header.as_bytes());
        for a in v4s {
            let SocketAddr::V4(a) = a else { unreachable!() };
            pkt.push(b'\\');
            pkt.extend_from_slice(&a.ip().octets());
            pkt.extend_from_slice(&a.port().to_be_bytes());
        }
        for a in v6s {
            let SocketAddr::V6(a) = a else { unreachable!() };
            pkt.push(b'/');
            pkt.extend_from_slice(&a.ip().octets());
            pkt.extend_from_slice(&a.port().to_be_bytes());
        }
        if eot {
            pkt.extend_from_slice(b"\\EOT\0\0\0");
        }
        pkt
    }

    fn info(challenge: &str, host: &str) -> Vec<u8> {
        let mut v = b"\xff\xff\xff\xff".to_vec();
        v.extend_from_slice(
            format!("infoResponse\n\\challenge\\{challenge}\\hostname\\{host}\\mapname\\oasis")
                .as_bytes(),
        );
        v
    }

    #[test]
    fn global_refresh_queries_masters_per_family() {
        let mut b = ServerBrowser::default();
        let m4 = v4([1, 2, 3, 4], PORT_MASTER);
        let m6: SocketAddr = "[2001:db8::1]:27950".parse().unwrap();
        let t0 = Instant::now();
        b.refresh_global(&[m4, m6], Some(m4), t0);
        let out = b.take_outgoing();
        let texts: Vec<(SocketAddr, String)> = out
            .iter()
            .map(|d| (d.to, String::from_utf8_lossy(&d.payload[4..]).into_owned()))
            .collect();
        assert!(texts.contains(&(m4, "getservers 84 full empty".to_owned())));
        assert!(texts.contains(&(m6, "getserversExt et 84 full empty".to_owned())));
        assert!(texts.contains(&(m4, "getBlockedServers 84".to_owned())));
        // IPv4 masters also get an `ipv6` extended query so IPv6-only servers are listed.
        assert!(texts.contains(&(m4, "getserversExt et 84 ipv6 full empty".to_owned())));
        assert_eq!(texts.len(), 4, "{texts:?}");

        // IPv4-only client: plain `getservers`, IPv6 masters skipped.
        let mut b = ServerBrowser::new(BrowserConfig {
            ipv6: false,
            ..BrowserConfig::default()
        });
        b.refresh_global(&[m4, m6], None, t0);
        let out = b.take_outgoing();
        assert_eq!(out.len(), 1);
        assert!(out[0].payload.ends_with(b"getservers 84 full empty"));
    }

    #[test]
    fn master_lists_dedupe_and_complete() {
        let mut b = ServerBrowser::default();
        let m1 = v4([1, 1, 1, 1], PORT_MASTER);
        let m2 = v4([2, 2, 2, 2], PORT_MASTER);
        let t0 = Instant::now();
        b.refresh_global(&[m1, m2], None, t0);
        b.take_outgoing();

        let s1 = v4([10, 0, 0, 1], 27960);
        let s2 = v4([10, 0, 0, 2], 27961);
        let s6: SocketAddr = "[2001:db8::42]:27960".parse().unwrap();
        assert!(b.handle_packet(
            m1,
            &master_list("getserversResponse", &[s1, s2], &[], false),
            t0
        ));
        assert!(b.handle_packet(
            m2,
            &master_list("getserversExtResponse", &[s1], &[s6], true),
            t0
        ));
        // Dual-stack: m2 also owes the `getservers` stream before it is finished.
        assert!(!b.take_events().iter().any(|e| matches!(
            e,
            BrowserEvent::MasterFinished { master, .. } if *master == m2
        )));
        assert!(b.handle_packet(m2, &master_list("getserversResponse", &[], &[], true), t0));
        // Spoofed list from a non-master is ignored.
        b.handle_packet(
            v4([6, 6, 6, 6], 1),
            &master_list("getserversResponse", &[v4([9, 9, 9, 9], 1)], &[], true),
            t0,
        );
        let addrs: Vec<_> = b.servers().iter().map(|s| s.address).collect();
        assert_eq!(addrs, vec![s1, s2, s6]);
        let ev = b.take_events();
        assert!(ev.contains(&BrowserEvent::MasterFinished {
            master: m2,
            servers: 2,
            timed_out: false
        }));
        assert!(b.is_refreshing());
    }

    #[test]
    fn pings_are_batched_rate_limited_and_time_out() {
        let cfg = BrowserConfig {
            max_in_flight: 2,
            max_pings_per_poll: 8,
            ..BrowserConfig::default()
        };
        let mut b = ServerBrowser::new(cfg);
        let t0 = Instant::now();
        let addrs: Vec<_> = (1..=3).map(|i| v4([10, 0, 0, i], 27960)).collect();
        for a in &addrs {
            b.add_server(*a, ServerSource::Manual);
        }
        b.poll(t0);
        let sent = b.take_outgoing();
        assert_eq!(sent.len(), 2, "concurrency limit");
        let query = format!("getinfo {}", b.challenge());
        assert!(sent.iter().all(|d| d.payload.ends_with(query.as_bytes())));

        // First server answers after 42 ms, freeing a slot for the third.
        let t1 = t0 + Duration::from_millis(42);
        let ch = b.challenge().to_owned();
        assert!(b.handle_packet(addrs[0], &info(&ch, "one"), t1));
        b.poll(t1);
        let sent = b.take_outgoing();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].to, addrs[2]);
        assert_eq!(b.server(addrs[0]).unwrap().ping_ms(), Some(42));
        assert_eq!(
            b.server(addrs[0])
                .unwrap()
                .info
                .as_ref()
                .unwrap()
                .get("hostname"),
            Some("one")
        );

        // Second times out at cl_maxPing (800 ms); third replies just in time.
        let t2 = t0 + Duration::from_millis(800);
        b.handle_packet(
            addrs[2],
            &info(&ch, "three"),
            t1 + Duration::from_millis(700),
        );
        b.poll(t2);
        assert_eq!(b.server(addrs[1]).unwrap().ping, PingState::TimedOut);
        assert_eq!(b.server(addrs[2]).unwrap().ping_ms(), Some(700));
        let ev = b.take_events();
        assert!(ev.contains(&BrowserEvent::PingTimedOut(addrs[1])));
        assert!(ev.contains(&BrowserEvent::RefreshComplete));
        assert!(!b.is_refreshing());
    }

    #[test]
    fn per_poll_rate_limit() {
        let cfg = BrowserConfig {
            max_in_flight: 100,
            max_pings_per_poll: 3,
            ..BrowserConfig::default()
        };
        let mut b = ServerBrowser::new(cfg);
        for i in 1..=10 {
            b.add_server(v4([10, 0, 1, i], 27960), ServerSource::Global);
        }
        let t0 = Instant::now();
        b.poll(t0);
        assert_eq!(b.take_outgoing().len(), 3);
        b.poll(t0);
        assert_eq!(b.take_outgoing().len(), 3);
        assert_eq!(b.pending_pings(), 10);
    }

    #[test]
    fn master_timeout_and_block_list() {
        let mut b = ServerBrowser::default();
        let m = v4([1, 1, 1, 1], PORT_MASTER);
        let t0 = Instant::now();
        b.refresh_global(&[m], Some(m), t0);
        b.take_outgoing();
        let bad = v4([10, 0, 0, 66], 27960);
        let good = v4([10, 0, 0, 7], 27960);
        b.handle_packet(
            m,
            &master_list("getserversResponse", &[bad, good], &[], false),
            t0,
        );
        b.handle_packet(
            m,
            &master_list("getBlockedServersResponse", &[bad], &[], true),
            t0,
        );
        assert!(b.server(bad).unwrap().blocked);
        b.poll(t0);
        let sent: Vec<_> = b.take_outgoing().into_iter().map(|d| d.to).collect();
        assert_eq!(sent, vec![good], "blocked servers are not pinged");
        b.poll(t0 + Duration::from_secs(3));
        let ev = b.take_events();
        assert!(ev.contains(&BrowserEvent::ServerBlocked(bad)));
        assert!(ev.contains(&BrowserEvent::MasterFinished {
            master: m,
            servers: 2,
            timed_out: true
        }));
    }

    #[test]
    fn lan_discovery_broadcasts_and_accepts_replies() {
        let mut b = ServerBrowser::default();
        let t0 = Instant::now();
        b.refresh_lan(t0);
        let out = b.take_outgoing();
        // 2 rounds x 4 ports x (broadcast + multicast).
        assert_eq!(out.len(), 16);
        let ports: HashSet<u16> = out.iter().map(|d| d.to.port()).collect();
        assert_eq!(ports, (27960..=27963).collect());
        assert!(out.iter().any(|d| d.to == v4([255, 255, 255, 255], 27961)));
        assert!(
            out.iter()
                .any(|d| d.to.ip() == IpAddr::V6(NET_MULTICAST_IP6))
        );

        let ch = b.challenge().to_owned();
        let lan = v4([192, 168, 1, 20], 27960);
        assert!(b.handle_packet(lan, &info(&ch, "lan box"), t0 + Duration::from_millis(3)));
        let row = b.server(lan).unwrap();
        assert_eq!(row.source, ServerSource::Lan);
        assert_eq!(row.ping_ms(), Some(3));
        b.poll(t0 + Duration::from_millis(10));
        assert!(b.take_outgoing().is_empty(), "LAN reply is not re-pinged");

        // After the window, unsolicited infoResponses are ignored.
        b.poll(t0 + Duration::from_secs(1));
        assert!(!b.handle_packet(
            v4([192, 168, 1, 21], 27960),
            &info(&ch, "x"),
            t0 + Duration::from_secs(1)
        ));
    }

    #[test]
    fn status_request_and_timeout() {
        let mut b = ServerBrowser::default();
        let s = v4([10, 0, 0, 9], 27960);
        let t0 = Instant::now();
        b.add_server(s, ServerSource::Manual);
        b.request_status(s, t0);
        let query = format!("getstatus {}", b.challenge());
        assert!(
            b.take_outgoing()
                .iter()
                .any(|d| d.to == s && d.payload.ends_with(query.as_bytes()))
        );
        let status = |ch: &str| {
            let mut v = b"\xff\xff\xff\xff".to_vec();
            v.extend_from_slice(
                format!("statusResponse\n\\challenge\\{ch}\\sv_hostname\\X\n5 20 \"^1A\"\n")
                    .as_bytes(),
            );
            v
        };
        // A spoofed reply (wrong challenge) or a malformed one keeps the request pending.
        assert!(!b.handle_packet(s, &status("nope"), t0));
        assert!(!b.handle_packet(s, b"\xff\xff\xff\xffstatusResponseX\n", t0));
        assert!(b.server(s).unwrap().status.is_none());
        let ch = b.challenge().to_owned();
        assert!(b.handle_packet(s, &status(&ch), t0 + Duration::from_millis(25)));
        let st = b.server(s).unwrap().status.as_ref().unwrap();
        assert_eq!(st.players.len(), 1);
        assert_eq!(st.ping_ms, 25);

        b.request_status(s, t0);
        b.poll(t0 + Duration::from_secs(5));
        assert!(b.take_events().contains(&BrowserEvent::StatusTimedOut(s)));
    }

    #[test]
    fn ipv6_disabled_skips_v6_rows_and_mapped_addresses_canonicalise() {
        let cfg = BrowserConfig {
            ipv6: false,
            ..BrowserConfig::default()
        };
        let mut b = ServerBrowser::new(cfg);
        let s6: SocketAddr = "[2001:db8::7]:27960".parse().unwrap();
        b.add_server(s6, ServerSource::Manual);
        b.poll(Instant::now());
        assert!(b.take_outgoing().is_empty());
        assert_eq!(b.server(s6).unwrap().ping, PingState::Skipped);

        let mapped: SocketAddr = "[::ffff:10.0.0.1]:27960".parse().unwrap();
        assert_eq!(canonical(mapped), v4([10, 0, 0, 1], 27960));
    }

    #[test]
    fn finished_master_streams_reject_spoofed_lists() {
        let mut b = ServerBrowser::default();
        let m = v4([1, 1, 1, 1], PORT_MASTER);
        let t0 = Instant::now();
        b.refresh_global(&[m], None, t0);
        b.take_outgoing();
        let s1 = v4([10, 0, 0, 1], 27960);
        b.handle_packet(m, &master_list("getserversResponse", &[s1], &[], true), t0);
        // Duplicate `getservers` stream after its EOT is ignored.
        b.handle_packet(
            m,
            &master_list("getserversResponse", &[v4([10, 0, 0, 2], 1)], &[], true),
            t0,
        );
        assert_eq!(b.servers().len(), 1);
        b.handle_packet(m, &master_list("getserversExtResponse", &[], &[], true), t0);
        let ch = b.challenge().to_owned();
        b.poll(t0);
        b.take_outgoing();
        b.handle_packet(s1, &info(&ch, "one"), t0);
        b.poll(t0);
        assert!(b.take_events().contains(&BrowserEvent::RefreshComplete));
        assert!(!b.is_refreshing());

        // Long after the refresh, a datagram spoofing the master's address is ignored: no row,
        // no refresh and no `getinfo` sent to the attacker's targets.
        let victim = v4([203, 0, 113, 9], 27960);
        for header in ["getserversResponse", "getserversExtResponse"] {
            b.handle_packet(m, &master_list(header, &[victim], &[], true), t0);
        }
        b.poll(t0 + Duration::from_secs(60));
        assert!(b.server(victim).is_none());
        assert!(!b.is_refreshing());
        assert!(b.take_outgoing().is_empty());
    }

    #[test]
    fn dual_stack_master_finishes_after_both_eots() {
        let mut b = ServerBrowser::default();
        let m = v4([1, 1, 1, 1], PORT_MASTER);
        let t0 = Instant::now();
        b.refresh_global(&[m], None, t0);
        b.take_outgoing();
        b.handle_packet(m, &master_list("getserversResponse", &[], &[], true), t0);
        b.poll(t0);
        assert!(
            b.is_refreshing(),
            "the ipv6 getserversExt stream is still open"
        );
        assert!(!b.take_events().iter().any(|e| matches!(
            e,
            BrowserEvent::MasterFinished { .. } | BrowserEvent::RefreshComplete
        )));
        let s6: SocketAddr = "[2001:db8::42]:27960".parse().unwrap();
        b.handle_packet(
            m,
            &master_list("getserversExtResponse", &[], &[s6], true),
            t0,
        );
        assert!(b.server(s6).is_some());
        assert!(b.take_events().contains(&BrowserEvent::MasterFinished {
            master: m,
            servers: 1,
            timed_out: false
        }));
    }

    #[test]
    fn rows_and_block_list_are_capped() {
        let mut b = ServerBrowser::new(BrowserConfig {
            ipv6: false,
            ..BrowserConfig::default()
        });
        let m = v4([1, 1, 1, 1], PORT_MASTER);
        let t0 = Instant::now();
        b.refresh_global(&[m], Some(m), t0);
        b.take_outgoing();
        let addrs: Vec<SocketAddr> = (0..MAX_GLOBAL_SERVERS + 100)
            .map(|i| {
                let i = u32::try_from(i).unwrap();
                SocketAddr::from(((0x0a00_0000 + i).to_be_bytes(), 27960))
            })
            .collect();
        for chunk in addrs.chunks(100) {
            b.handle_packet(m, &master_list("getserversResponse", chunk, &[], false), t0);
            b.handle_packet(
                m,
                &master_list("getBlockedServersResponse", chunk, &[], false),
                t0,
            );
        }
        assert_eq!(b.servers().len(), MAX_GLOBAL_SERVERS);
        assert!(b.pending_pings() <= MAX_GLOBAL_SERVERS);
        assert!(b.blocked.len() <= MAX_GLOBAL_SERVERS);
        // Manual rows have their own budget.
        assert!(b.add_server(v4([192, 0, 2, 1], 27960), ServerSource::Manual));
    }

    #[test]
    fn info_replies_are_validated_before_mutating_state() {
        let mut b = ServerBrowser::default();
        let t0 = Instant::now();
        let s = v4([10, 0, 0, 5], 27960);
        b.add_server(s, ServerSource::Manual);
        b.poll(t0);
        b.take_outgoing();
        let ch = b.challenge().to_owned();
        // Wrong challenge, missing delimiter and malformed packets are not consumed.
        assert!(!b.handle_packet(s, &info("spoofed", "evil"), t0));
        let mut glued = b"\xff\xff\xff\xffinfoResponseX\n".to_vec();
        glued.extend_from_slice(format!("\\challenge\\{ch}").as_bytes());
        assert!(!b.handle_packet(s, &glued, t0));
        assert!(matches!(b.server(s).unwrap().ping, PingState::InFlight(_)));
        assert!(b.server(s).unwrap().info.is_none());
        // The in-flight ping then times out with an event.
        b.poll(t0 + Duration::from_secs(1));
        assert!(b.take_events().contains(&BrowserEvent::PingTimedOut(s)));
        assert_eq!(b.pending_pings(), 0);
        // A late reply for a timed-out row does not overwrite anything.
        assert!(!b.handle_packet(s, &info(&ch, "late"), t0 + Duration::from_secs(2)));
        assert!(b.server(s).unwrap().info.is_none());
        assert_eq!(b.server(s).unwrap().ping, PingState::TimedOut);
    }

    #[test]
    fn lan_scan_ignores_malformed_blocked_and_spoofed_replies() {
        let mut b = ServerBrowser::default();
        let m = v4([1, 1, 1, 1], PORT_MASTER);
        let t0 = Instant::now();
        b.refresh_global(&[], Some(m), t0);
        let bad = v4([192, 168, 1, 66], 27960);
        b.handle_packet(
            m,
            &master_list("getBlockedServersResponse", &[bad], &[], true),
            t0,
        );
        b.refresh_lan(t0);
        b.take_outgoing();
        let ch = b.challenge().to_owned();
        let phantom = v4([192, 168, 1, 30], 27960);
        assert!(!b.handle_packet(phantom, b"\xff\xff\xff\xffinfoResponse", t0));
        assert!(!b.handle_packet(phantom, &info("wrong", "x"), t0));
        assert!(b.server(phantom).is_none(), "no phantom rows");
        assert!(!b.handle_packet(bad, &info(&ch, "blocked"), t0));
        assert!(
            b.server(bad).is_none(),
            "blocked servers stay out of the LAN list"
        );
        assert_eq!(b.pending_pings(), 0);
    }

    #[test]
    fn disabled_family_rows_are_never_pinged() {
        let mut b = ServerBrowser::new(BrowserConfig {
            ipv6: false,
            ..BrowserConfig::default()
        });
        let s6: SocketAddr = "[2001:db8::7]:27960".parse().unwrap();
        b.add_server(s6, ServerSource::Manual);
        b.ping_server(s6);
        b.poll(Instant::now());
        assert!(b.take_outgoing().is_empty());
        assert_eq!(b.server(s6).unwrap().ping, PingState::Skipped);
        assert_eq!(b.pending_pings(), 0);

        // A row queued before IPv6 was disabled is skipped instead of taking a slot.
        let mut b = ServerBrowser::default();
        b.add_server(s6, ServerSource::Manual);
        b.config_mut().ipv6 = false;
        b.poll(Instant::now());
        assert!(b.take_outgoing().is_empty());
        assert_eq!(b.server(s6).unwrap().ping, PingState::Skipped);
    }

    #[test]
    fn mapped_master_addresses_are_canonical() {
        let mut b = ServerBrowser::default();
        let mapped: SocketAddr = "[::ffff:1.1.1.1]:27950".parse().unwrap();
        let m = v4([1, 1, 1, 1], PORT_MASTER);
        let t0 = Instant::now();
        b.refresh_global(&[mapped], Some(mapped), t0);
        let out = b.take_outgoing();
        assert!(out.iter().all(|d| d.to == m), "{out:?}");
        let s1 = v4([10, 0, 0, 1], 27960);
        b.handle_packet(
            mapped,
            &master_list("getserversResponse", &[s1], &[], true),
            t0,
        );
        assert!(b.server(s1).is_some());
        assert_eq!(
            resolve_master("[::ffff:1.1.1.1]:27950", true, false).unwrap(),
            vec![m]
        );
    }

    #[test]
    fn config_from_cvars() {
        let mut cvars = CvarRegistry::new();
        register_browser_cvars(&mut cvars).unwrap();
        for i in 1..=MAX_MASTER_SERVERS {
            let name = format!("sv_master{i}");
            assert!(
                cvars
                    .get(&name)
                    .unwrap()
                    .flags()
                    .contains(CvarFlags::PROTECTED),
                "{name} must be PROTECTED"
            );
        }
        let cfg = BrowserConfig::from_cvars(&cvars);
        assert_eq!(
            cfg.masters,
            vec![
                ID_MASTER_SERVER_NAME.to_owned(),
                MASTER_SERVER_NAME.to_owned()
            ]
        );
        assert!(cfg.ipv4 && cfg.ipv6);
        cvars.set("sv_master3", "[2001:db8::5]:27951").unwrap();
        cvars.set(CL_MAXPING, "50").unwrap();
        let cfg = BrowserConfig::from_cvars(&cvars);
        assert_eq!(cfg.masters.len(), 3);
        assert_eq!(cfg.max_ping, Duration::from_millis(100));
        assert_eq!(
            resolve_master("[2001:db8::5]:27951", true, true).unwrap(),
            vec!["[2001:db8::5]:27951".parse::<SocketAddr>().unwrap()]
        );
        assert_eq!(
            resolve_master("127.0.0.1", true, false).unwrap(),
            vec![v4([127, 0, 0, 1], PORT_MASTER)]
        );
    }

    #[test]
    fn master_list_promotes_manual_row_to_global_and_repings() {
        let mut b = ServerBrowser::default();
        let t0 = Instant::now();
        let srv = v4([10, 0, 0, 9], 27960);
        b.ping_server(srv);
        b.poll(t0);
        b.take_outgoing();
        let ch = b.challenge().to_owned();
        assert!(b.handle_packet(srv, &info(&ch, "RecentSrv"), t0 + Duration::from_millis(25)));
        b.poll(t0 + Duration::from_millis(25));
        b.take_events();
        assert_eq!(b.server(srv).unwrap().source, ServerSource::Manual);

        let master = v4([1, 1, 1, 1], PORT_MASTER);
        let t1 = t0 + Duration::from_secs(1);
        b.refresh_global(&[master], None, t1);
        b.take_outgoing();
        assert!(b.handle_packet(
            master,
            &master_list("getserversResponse", &[srv], &[], true),
            t1,
        ));
        let row = b.server(srv).unwrap();
        assert_eq!(row.source, ServerSource::Global);
        assert_eq!(row.ping, PingState::Queued);
        assert_eq!(b.pending_pings(), 1);
    }
}
