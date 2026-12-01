//! Out-of-band console queries: `rcon` (`CL_Rcon_f`), `serverstatus` (`CL_ServerStatus_f`),
//! `ping` (`CL_Ping_f`) and the blocking `getstatus` probe.

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use super::{ConnectionState, NetClient};
use crate::address::{AddressFamily, resolve_server_address};
use crate::error::NetError;
use crate::msg::MAX_MSGLEN;
use crate::oob::{ServerStatus, build_getinfo, build_getstatus, build_rcon, parse_status_response};

const MAX_PENDING_QUERIES: usize = 32;

impl NetClient {
    /// `rcon <command>` (`CL_Rcon_f`): send to the connected server, or to `rcon_address`
    /// (`rconAddress`) when not connected. Replies arrive as
    /// [`ClientEvent::Print`](super::ClientEvent::Print).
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

    fn track_query(&mut self, to: SocketAddr) {
        self.pending_queries.retain(|(addr, _)| *addr != to);
        if self.pending_queries.len() >= MAX_PENDING_QUERIES {
            self.pending_queries.remove(0);
        }
        self.pending_queries.push((to, Instant::now()));
    }

    pub(super) fn take_query_ping(&mut self, from: SocketAddr) -> Option<u32> {
        let idx = self.pending_queries.iter().position(|(a, _)| *a == from)?;
        let (_, sent) = self.pending_queries.remove(idx);
        Some(u32::try_from(sent.elapsed().as_millis()).unwrap_or(u32::MAX))
    }
}
