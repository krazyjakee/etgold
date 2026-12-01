//! Browser tunables from the `sv_master1..5`, `com_masterServer`, `cl_maxPing` and
//! `net_enabled` cvars, and master address resolution.

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::time::Duration;

use etgold_cvar::{CvarError, CvarFlags, CvarRegistry};

use super::{
    DEFAULT_MAX_PING_MS, GAMENAME_STRING, ID_MASTER_SERVER_NAME, MASTER_SERVER_NAME,
    MAX_MASTER_SERVERS, MAX_PINGREQUESTS, NUM_LAN_PORTS, PORT_MASTER, canonical,
};
use crate::address::{PORT_SERVER, ServerTarget};
use crate::error::NetError;
use crate::protocol::PROTOCOL_VERSION;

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
