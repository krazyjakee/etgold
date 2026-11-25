//! Non-blocking IPv4/IPv6 UDP transport built over [`socket2::Socket`].

use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

use socket2::{Domain, Protocol, SockAddr, Socket, Type};

use crate::error::NetError;

/// Default UDP socket receive buffer size (256 KiB, accommodates bursty gamestate fragments).
pub const DEFAULT_RECV_BUFFER_SIZE: usize = 256 * 1024;
/// Default UDP socket send buffer size (256 KiB).
pub const DEFAULT_SEND_BUFFER_SIZE: usize = 256 * 1024;

/// Configuration for [`UdpTransport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UdpTransportConfig {
    /// Optional OS receive buffer size (`SO_RCVBUF`).
    pub recv_buffer_size: Option<usize>,
    /// Optional OS send buffer size (`SO_SNDBUF`).
    pub send_buffer_size: Option<usize>,
    /// Enable `SO_REUSEADDR` before binding.
    pub reuse_address: bool,
    /// Optional `IPV6_V6ONLY` setting when binding an IPv6 socket.
    pub only_v6: Option<bool>,
}

impl Default for UdpTransportConfig {
    fn default() -> Self {
        Self {
            recv_buffer_size: Some(DEFAULT_RECV_BUFFER_SIZE),
            send_buffer_size: Some(DEFAULT_SEND_BUFFER_SIZE),
            reuse_address: false,
            only_v6: None,
        }
    }
}

/// Non-blocking IPv4/IPv6 UDP socket wrapper configured via `socket2`.
#[derive(Debug)]
pub struct UdpTransport {
    socket: UdpSocket,
    local_addr: SocketAddr,
}

impl UdpTransport {
    /// Bind a new non-blocking UDP socket to `bind_addr` using `config`.
    ///
    /// Supports both IPv4 (e.g. `0.0.0.0:0`, `127.0.0.1:0`) and IPv6 (e.g. `[::]:0`, `[::1]:0`).
    pub fn bind(bind_addr: SocketAddr, config: UdpTransportConfig) -> Result<Self, NetError> {
        let domain = match bind_addr {
            SocketAddr::V4(_) => Domain::IPV4,
            SocketAddr::V6(_) => Domain::IPV6,
        };

        let raw = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
        raw.set_reuse_address(config.reuse_address)?;

        if bind_addr.is_ipv6()
            && let Some(only_v6) = config.only_v6
        {
            raw.set_only_v6(only_v6)?;
        }

        if let Some(recv_size) = config.recv_buffer_size {
            // Best-effort OS buffer sizing: some containers clamp SO_RCVBUF.
            let _ = raw.set_recv_buffer_size(recv_size);
        }
        if let Some(send_size) = config.send_buffer_size {
            let _ = raw.set_send_buffer_size(send_size);
        }

        raw.set_nonblocking(true)?;
        raw.bind(&SockAddr::from(bind_addr))?;

        let socket: UdpSocket = raw.into();
        let local_addr = socket.local_addr()?;

        Ok(Self { socket, local_addr })
    }

    /// Bind an ephemeral IPv4 non-blocking UDP socket (`0.0.0.0:0`) with default buffer sizes.
    pub fn bind_ephemeral_v4() -> Result<Self, NetError> {
        Self::bind(
            SocketAddr::from(([0, 0, 0, 0], 0)),
            UdpTransportConfig::default(),
        )
    }

    /// Bind an ephemeral IPv6 non-blocking UDP socket (`[::]:0`) with default buffer sizes.
    pub fn bind_ephemeral_v6() -> Result<Self, NetError> {
        Self::bind(
            SocketAddr::from(([0u16; 8], 0)),
            UdpTransportConfig::default(),
        )
    }

    /// Return the bound local socket address.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Borrow the underlying standard library [`UdpSocket`].
    #[must_use]
    pub fn as_std(&self) -> &UdpSocket {
        &self.socket
    }

    /// Send a datagram to `target` without blocking.
    pub fn send_to(&self, payload: &[u8], target: SocketAddr) -> Result<usize, NetError> {
        Ok(self.socket.send_to(payload, target)?)
    }

    /// Attempt to receive a single datagram without blocking.
    ///
    /// Returns `Ok(None)` when no packet is currently queued (`WouldBlock`).
    pub fn try_recv_from(&self, buf: &mut [u8]) -> Result<Option<(usize, SocketAddr)>, NetError> {
        match self.socket.recv_from(buf) {
            Ok((len, addr)) => Ok(Some((len, addr))),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(err) => Err(NetError::Io(err)),
        }
    }

    /// Poll for a single datagram up to `timeout` while keeping the socket non-blocking.
    pub fn recv_with_timeout(
        &self,
        buf: &mut [u8],
        timeout: Duration,
    ) -> Result<Option<(usize, SocketAddr)>, NetError> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(pkt) = self.try_recv_from(buf)? {
                return Ok(Some(pkt));
            }
            if Instant::now() >= deadline {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_ipv4_nonblocking_send_recv() {
        let a = UdpTransport::bind(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            UdpTransportConfig::default(),
        )
        .unwrap();
        let b = UdpTransport::bind(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            UdpTransportConfig::default(),
        )
        .unwrap();

        let mut buf = [0u8; 64];
        assert!(b.try_recv_from(&mut buf).unwrap().is_none());

        a.send_to(b"etgold-ping", b.local_addr()).unwrap();
        let (len, from) = b
            .recv_with_timeout(&mut buf, Duration::from_secs(1))
            .unwrap()
            .expect("expected loopback datagram");
        assert_eq!(&buf[..len], b"etgold-ping");
        assert_eq!(from, a.local_addr());
    }
}
