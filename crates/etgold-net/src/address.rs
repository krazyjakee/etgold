//! Server address strings: `host[:port]`, `[v6]:port`, bare IPv6 and `et://host[:port][/password]`
//! (`NET_StringToAdr` in `qcommon/net_chan.c`, `CL_Connect_f` in `client/cl_main.c`).

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};

use crate::error::NetError;

/// Default game server port (`PORT_SERVER`).
pub const PORT_SERVER: u16 = 27960;

/// Address family restriction (`connect -4` / `connect -6`, `NA_UNSPEC`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum AddressFamily {
    /// Any family; IPv4 results are preferred, as in `Sys_StringToSockaddr`.
    #[default]
    Any,
    /// IPv4 only (`-4`).
    V4,
    /// IPv6 only (`-6`).
    V6,
}

impl AddressFamily {
    /// Parse a `connect`/`ping`/`serverstatus` family flag (`-4` / `-6`).
    #[must_use]
    pub fn from_flag(flag: &str) -> Option<Self> {
        match flag {
            "-4" => Some(Self::V4),
            "-6" => Some(Self::V6),
            _ => None,
        }
    }

    fn accepts(self, addr: &SocketAddr) -> bool {
        match self {
            Self::Any => true,
            Self::V4 => addr.is_ipv4(),
            Self::V6 => addr.is_ipv6(),
        }
    }
}

/// A parsed, not yet resolved, server address string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerTarget {
    /// Host name or IP literal (IPv6 without brackets).
    pub host: String,
    /// Explicit port, if any.
    pub port: Option<u16>,
    /// Password from an `et://host/password` link (`password` userinfo cvar).
    pub password: Option<String>,
    /// Address string without the `et://` scheme / password (`cls.servername`).
    pub server_name: String,
}

impl ServerTarget {
    /// Parse `s` per `NET_StringToAdr` (after stripping an `et://` scheme and `/password`).
    pub fn parse(s: &str) -> Result<Self, NetError> {
        let mut text = s.trim();
        let mut password = None;
        if text
            .get(..5)
            .is_some_and(|p| p.eq_ignore_ascii_case("et://"))
        {
            text = &text[5..];
            if let Some(slash) = text.find('/')
                && slash > 0
            {
                let pw = &text[slash + 1..];
                if !pw.is_empty() {
                    password = Some(pw.to_owned());
                }
                text = &text[..slash];
            }
        }
        if text.is_empty() {
            return Err(NetError::BadAddress(s.to_owned()));
        }

        let (host, port_str) = if text.starts_with('[') || text.matches(':').count() > 1 {
            // IPv6: `[addr]:port`, `[addr]`, or bare `addr` (no port possible).
            let inner = text.strip_prefix('[').unwrap_or(text);
            match inner.find(']') {
                Some(end) => {
                    let after = &inner[end + 1..];
                    (&inner[..end], after.strip_prefix(':'))
                }
                None => (inner, None),
            }
        } else {
            match text.split_once(':') {
                Some((h, p)) => (h, Some(p)),
                None => (text, None),
            }
        };

        if host.is_empty() {
            return Err(NetError::BadAddress(s.to_owned()));
        }
        let port = match port_str {
            Some(p) => Some(
                p.trim()
                    .parse::<u16>()
                    .map_err(|_| NetError::BadAddress(s.to_owned()))?,
            ),
            None => None,
        };

        Ok(Self {
            host: host.to_owned(),
            port,
            password,
            server_name: text.to_owned(),
        })
    }

    /// Effective port (`PORT_SERVER` when missing or `0`).
    #[must_use]
    pub fn port_or_default(&self) -> u16 {
        match self.port {
            Some(p) if p != 0 => p,
            _ => PORT_SERVER,
        }
    }

    /// Resolve via IP literal parsing or the system resolver, honouring `family`.
    pub fn resolve(&self, family: AddressFamily) -> Result<SocketAddr, NetError> {
        let port = self.port_or_default();
        if let Ok(ip) = self.host.parse::<IpAddr>() {
            let addr = SocketAddr::new(ip, port);
            return if family.accepts(&addr) {
                Ok(addr)
            } else {
                Err(NetError::BadAddress(format!(
                    "{} is not an {family:?} address",
                    self.host
                )))
            };
        }

        let candidates: Vec<SocketAddr> = (self.host.as_str(), port)
            .to_socket_addrs()
            .map_err(|err| NetError::BadAddress(format!("{}: {err}", self.host)))?
            .filter(|a| family.accepts(a))
            .collect();
        candidates
            .iter()
            .find(|a| a.is_ipv4())
            .or_else(|| candidates.first())
            .copied()
            .ok_or_else(|| NetError::BadAddress(format!("{}: no usable address", self.host)))
    }
}

/// Parse and resolve a server address string in one step.
pub fn resolve_server_address(s: &str, family: AddressFamily) -> Result<SocketAddr, NetError> {
    ServerTarget::parse(s)?.resolve(family)
}

/// Unspecified bind address (`0.0.0.0:0` / `[::]:0`) of the same family as `peer`.
#[must_use]
pub fn unspecified_bind_for(peer: &SocketAddr) -> SocketAddr {
    match peer {
        SocketAddr::V4(_) => SocketAddr::from(([0, 0, 0, 0], 0)),
        SocketAddr::V6(_) => SocketAddr::from(([0u16; 8], 0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_host_port_ipv6_and_et_links() {
        let t = ServerTarget::parse("etl.example.org").unwrap();
        assert_eq!((t.host.as_str(), t.port), ("etl.example.org", None));
        assert_eq!(t.port_or_default(), 27960);

        let t = ServerTarget::parse("etl.example.org:27961").unwrap();
        assert_eq!((t.host.as_str(), t.port), ("etl.example.org", Some(27961)));

        let t = ServerTarget::parse("[::1]:27960").unwrap();
        assert_eq!((t.host.as_str(), t.port), ("::1", Some(27960)));

        let t = ServerTarget::parse("[2001:db8::1]").unwrap();
        assert_eq!((t.host.as_str(), t.port), ("2001:db8::1", None));

        let t = ServerTarget::parse("2001:db8::1").unwrap();
        assert_eq!((t.host.as_str(), t.port), ("2001:db8::1", None));

        let t = ServerTarget::parse("ET://10.0.0.5:27970/secret").unwrap();
        assert_eq!((t.host.as_str(), t.port), ("10.0.0.5", Some(27970)));
        assert_eq!(t.password.as_deref(), Some("secret"));
        assert_eq!(t.server_name, "10.0.0.5:27970");

        assert!(ServerTarget::parse("").is_err());
        assert!(ServerTarget::parse("host:notaport").is_err());
    }

    #[test]
    fn resolves_literals_with_family_filter() {
        assert_eq!(
            resolve_server_address("[::1]:27960", AddressFamily::Any).unwrap(),
            "[::1]:27960".parse::<SocketAddr>().unwrap()
        );
        assert_eq!(
            resolve_server_address("127.0.0.1", AddressFamily::Any).unwrap(),
            SocketAddr::from(([127, 0, 0, 1], PORT_SERVER))
        );
        assert!(resolve_server_address("127.0.0.1", AddressFamily::V6).is_err());
        assert_eq!(
            resolve_server_address("127.0.0.1:0", AddressFamily::V4)
                .unwrap()
                .port(),
            PORT_SERVER
        );
    }

    #[test]
    fn resolves_hostnames_via_system_resolver() {
        // `localhost` is resolvable without network access on every supported platform.
        let addr = resolve_server_address("localhost:27961", AddressFamily::Any).unwrap();
        assert!(addr.ip().is_loopback());
        assert_eq!(addr.port(), 27961);
    }

    #[test]
    fn bind_family_matches_peer() {
        let v6: SocketAddr = "[::1]:27960".parse().unwrap();
        assert!(unspecified_bind_for(&v6).is_ipv6());
        assert!(unspecified_bind_for(&SocketAddr::from(([1, 2, 3, 4], 1))).is_ipv4());
    }
}
