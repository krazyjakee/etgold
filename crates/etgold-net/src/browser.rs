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
use std::net::{IpAddr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::time::{Duration, Instant};

use etgold_cvar::InfoString;
use serde::{Deserialize, Serialize};
use tracing::{debug, trace};

use crate::oob::{
    EtGoldServerMode, ServerListKind, ServerStatus, build_get_blocked_servers, build_getinfo,
    build_getservers_ext_query, build_getservers_query, build_getstatus, is_oob_packet,
    parse_info_response, parse_server_list, parse_status_response,
};
use crate::systeminfo::{SemVer, satisfies_etgold_min};

mod config;
mod service;

pub use config::{BrowserConfig, register_browser_cvars, resolve_master};
pub use service::BrowserService;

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
    /// Parsed ETGold server mode (`etgold_mode`), if advertised.
    pub etgold_mode: Option<EtGoldServerMode>,
    /// Parsed minimum ETGold client version (`etgold_min`), if advertised.
    pub etgold_min: Option<SemVer>,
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

    /// Returns `true` when `client_ver` satisfies this server's `etgold_min` requirement
    /// (always `true` when `etgold_min` is absent).
    #[must_use]
    pub const fn is_compatible_with_client(&self, client_ver: SemVer) -> bool {
        satisfies_etgold_min(client_ver, self.etgold_min)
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
            etgold_mode: None,
            etgold_min: None,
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
        let parsed = match parse_info_response(data, from, 0) {
            Ok(info) => info,
            Err(err) => {
                debug!(%from, %err, "malformed infoResponse");
                return false;
            }
        };
        if !self.challenge_matches(&parsed.info) {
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
        s.etgold_mode = parsed.etgold_mode;
        s.etgold_min = parsed.etgold_min;
        s.info = Some(parsed.info);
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
            let row = &mut self.servers[i];
            if status.etgold_mode.is_some() {
                row.etgold_mode = status.etgold_mode;
            }
            if status.etgold_min.is_some() {
                row.etgold_min = status.etgold_min;
            }
            row.status = Some(status.clone());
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

#[cfg(test)]
mod tests;
