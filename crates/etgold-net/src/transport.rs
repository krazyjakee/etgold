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
/// Dedicated server UDP socket receive buffer size (4 MiB, absorbs 128-256 player bursts).
pub const SERVER_RECV_BUFFER_SIZE: usize = 4 * 1024 * 1024;
/// Dedicated server UDP socket send buffer size (8 MiB, absorbs map-change gamestate bursts).
pub const SERVER_SEND_BUFFER_SIZE: usize = 8 * 1024 * 1024;
/// Maximum datagrams submitted per batched `recvmmsg` / `sendmmsg` syscall.
pub const MAX_BATCH_SIZE: usize = 64;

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

impl UdpTransportConfig {
    /// Configuration tuned for dedicated servers (`4 MiB` `SO_RCVBUF`, `8 MiB` `SO_SNDBUF`).
    #[must_use]
    pub fn server() -> Self {
        Self {
            recv_buffer_size: Some(SERVER_RECV_BUFFER_SIZE),
            send_buffer_size: Some(SERVER_SEND_BUFFER_SIZE),
            ..Self::default()
        }
    }

    /// Override OS socket receive and send buffer sizes (`SO_RCVBUF` / `SO_SNDBUF`).
    #[must_use]
    pub const fn with_buffer_sizes(mut self, recv_bytes: usize, send_bytes: usize) -> Self {
        self.recv_buffer_size = Some(recv_bytes);
        self.send_buffer_size = Some(send_bytes);
        self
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

    /// Receive up to `bufs.len()` datagrams without blocking.
    ///
    /// Clears `out` and pushes `(len, peer_addr)` for each received datagram `i` written into
    /// `bufs[i].as_mut()[..len]`, returning the number of datagrams received (`0` on `WouldBlock`).
    ///
    /// Uses Linux `recvmmsg(2)` in chunks of [`MAX_BATCH_SIZE`] on 64-bit little-endian Linux
    /// (`x86_64`, `aarch64`, `riscv64`) and falls back to a non-blocking `recv_from` loop
    /// elsewhere.
    pub fn recv_batch<B: AsMut<[u8]>>(
        &self,
        bufs: &mut [B],
        out: &mut Vec<(usize, SocketAddr)>,
    ) -> Result<usize, NetError> {
        #[cfg(all(
            target_os = "linux",
            target_pointer_width = "64",
            target_endian = "little",
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "riscv64"
            )
        ))]
        {
            linux_mmsg::recv_batch(&self.socket, bufs, out)
        }
        #[cfg(not(all(
            target_os = "linux",
            target_pointer_width = "64",
            target_endian = "little",
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "riscv64"
            )
        )))]
        {
            self.recv_batch_fallback(bufs, out)
        }
    }

    /// Send a batch of `(payload, target)` datagrams without blocking.
    ///
    /// Returns the number of datagrams accepted by the OS. Stops without error on `WouldBlock`.
    ///
    /// Uses Linux `sendmmsg(2)` in chunks of [`MAX_BATCH_SIZE`] on 64-bit little-endian Linux
    /// (`x86_64`, `aarch64`, `riscv64`) and falls back to a non-blocking `send_to` loop elsewhere.
    pub fn send_batch<P: AsRef<[u8]>>(
        &self,
        packets: &[(P, SocketAddr)],
    ) -> Result<usize, NetError> {
        #[cfg(all(
            target_os = "linux",
            target_pointer_width = "64",
            target_endian = "little",
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "riscv64"
            )
        ))]
        {
            linux_mmsg::send_batch(&self.socket, packets)
        }
        #[cfg(not(all(
            target_os = "linux",
            target_pointer_width = "64",
            target_endian = "little",
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "riscv64"
            )
        )))]
        {
            self.send_batch_fallback(packets)
        }
    }

    #[cfg(any(
        test,
        not(all(
            target_os = "linux",
            target_pointer_width = "64",
            target_endian = "little",
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "riscv64"
            )
        ))
    ))]
    fn recv_batch_fallback<B: AsMut<[u8]>>(
        &self,
        bufs: &mut [B],
        out: &mut Vec<(usize, SocketAddr)>,
    ) -> Result<usize, NetError> {
        out.clear();
        let mut total = 0usize;
        for buf in bufs {
            loop {
                match self.socket.recv_from(buf.as_mut()) {
                    Ok((len, addr)) => {
                        out.push((len, addr));
                        total += 1;
                        break;
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => return Ok(total),
                    Err(err) => {
                        if total > 0 {
                            return Ok(total);
                        }
                        return Err(NetError::Io(err));
                    }
                }
            }
        }
        Ok(total)
    }

    #[cfg(any(
        test,
        not(all(
            target_os = "linux",
            target_pointer_width = "64",
            target_endian = "little",
            any(
                target_arch = "x86_64",
                target_arch = "aarch64",
                target_arch = "riscv64"
            )
        ))
    ))]
    fn send_batch_fallback<P: AsRef<[u8]>>(
        &self,
        packets: &[(P, SocketAddr)],
    ) -> Result<usize, NetError> {
        let mut sent = 0usize;
        for (payload, target) in packets {
            loop {
                match self.socket.send_to(payload.as_ref(), *target) {
                    Ok(_) => {
                        sent += 1;
                        break;
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => return Ok(sent),
                    Err(err) => {
                        if sent > 0 {
                            return Ok(sent);
                        }
                        return Err(NetError::Io(err));
                    }
                }
            }
        }
        Ok(sent)
    }
}

#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    target_endian = "little",
    any(
        target_arch = "x86_64",
        target_arch = "aarch64",
        target_arch = "riscv64"
    )
))]
mod linux_mmsg {
    use std::ffi::{c_int, c_uint, c_void};
    use std::io;
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6, UdpSocket};
    use std::os::fd::AsRawFd;

    use super::{MAX_BATCH_SIZE, NetError};

    /// Linux `MSG_DONTWAIT` flag on x86_64 / aarch64 / riscv64 (`bits/socket.h`).
    const MSG_DONTWAIT: c_int = 0x40;
    /// Linux `AF_INET` address family.
    const AF_INET: u16 = 2;
    /// Linux `AF_INET6` address family.
    const AF_INET6: u16 = 10;
    /// Byte size of Linux `struct sockaddr_in`.
    const SOCKADDR_IN_LEN: u32 = 16;
    /// Byte size of Linux `struct sockaddr_in6`.
    const SOCKADDR_IN6_LEN: u32 = 28;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct IoVec {
        iov_base: *mut c_void,
        iov_len: usize,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MsgHdr {
        msg_name: *mut c_void,
        msg_namelen: u32,
        msg_iov: *mut IoVec,
        msg_iovlen: usize,
        msg_control: *mut c_void,
        msg_controllen: usize,
        msg_flags: c_int,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MmsgHdr {
        msg_hdr: MsgHdr,
        msg_len: c_uint,
    }

    impl MmsgHdr {
        const fn zeroed() -> Self {
            Self {
                msg_hdr: MsgHdr {
                    msg_name: std::ptr::null_mut(),
                    msg_namelen: 0,
                    msg_iov: std::ptr::null_mut(),
                    msg_iovlen: 0,
                    msg_control: std::ptr::null_mut(),
                    msg_controllen: 0,
                    msg_flags: 0,
                },
                msg_len: 0,
            }
        }
    }

    #[repr(C, align(8))]
    #[derive(Clone, Copy)]
    pub(super) struct SockAddrStorage {
        raw: [u8; 128],
    }

    impl SockAddrStorage {
        const fn zeroed() -> Self {
            Self { raw: [0u8; 128] }
        }
    }

    // Compile-time ABI checks matching 64-bit Linux `sys/socket.h` / `bits/socket.h`.
    const _: () = assert!(size_of::<IoVec>() == 16);
    const _: () = assert!(size_of::<MsgHdr>() == 56);
    const _: () = assert!(size_of::<MmsgHdr>() == 64);
    const _: () = assert!(size_of::<SockAddrStorage>() == 128);

    // SAFETY: Standard POSIX/Linux libc symbols `recvmmsg` and `sendmmsg` matching
    // `<sys/socket.h>` on 64-bit Linux (`timeout` is passed as `NULL`).
    unsafe extern "C" {
        fn recvmmsg(
            sockfd: c_int,
            msgvec: *mut MmsgHdr,
            vlen: c_uint,
            flags: c_int,
            timeout: *mut c_void,
        ) -> c_int;

        fn sendmmsg(sockfd: c_int, msgvec: *mut MmsgHdr, vlen: c_uint, flags: c_int) -> c_int;
    }

    pub(super) fn socket_addr_to_storage(addr: SocketAddr) -> (SockAddrStorage, u32) {
        let mut storage = SockAddrStorage::zeroed();
        match addr {
            SocketAddr::V4(v4) => {
                storage.raw[0..2].copy_from_slice(&AF_INET.to_ne_bytes());
                storage.raw[2..4].copy_from_slice(&v4.port().to_be_bytes());
                storage.raw[4..8].copy_from_slice(&v4.ip().octets());
                (storage, SOCKADDR_IN_LEN)
            }
            SocketAddr::V6(v6) => {
                storage.raw[0..2].copy_from_slice(&AF_INET6.to_ne_bytes());
                storage.raw[2..4].copy_from_slice(&v6.port().to_be_bytes());
                storage.raw[4..8].copy_from_slice(&v6.flowinfo().to_be_bytes());
                storage.raw[8..24].copy_from_slice(&v6.ip().octets());
                storage.raw[24..28].copy_from_slice(&v6.scope_id().to_ne_bytes());
                (storage, SOCKADDR_IN6_LEN)
            }
        }
    }

    pub(super) fn storage_to_socket_addr(
        storage: &SockAddrStorage,
        namelen: u32,
    ) -> Option<SocketAddr> {
        if namelen < 2 {
            return None;
        }
        let family = u16::from_ne_bytes([storage.raw[0], storage.raw[1]]);
        if family == AF_INET && namelen >= SOCKADDR_IN_LEN {
            let port = u16::from_be_bytes([storage.raw[2], storage.raw[3]]);
            let ip = Ipv4Addr::new(
                storage.raw[4],
                storage.raw[5],
                storage.raw[6],
                storage.raw[7],
            );
            Some(SocketAddr::V4(SocketAddrV4::new(ip, port)))
        } else if family == AF_INET6 && namelen >= SOCKADDR_IN6_LEN {
            let port = u16::from_be_bytes([storage.raw[2], storage.raw[3]]);
            let flowinfo = u32::from_be_bytes([
                storage.raw[4],
                storage.raw[5],
                storage.raw[6],
                storage.raw[7],
            ]);
            let mut octets = [0u8; 16];
            octets.copy_from_slice(&storage.raw[8..24]);
            let scope_id = u32::from_ne_bytes([
                storage.raw[24],
                storage.raw[25],
                storage.raw[26],
                storage.raw[27],
            ]);
            Some(SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(octets),
                port,
                flowinfo,
                scope_id,
            )))
        } else {
            None
        }
    }

    pub(super) fn recv_batch<B: AsMut<[u8]>>(
        socket: &UdpSocket,
        bufs: &mut [B],
        out: &mut Vec<(usize, SocketAddr)>,
    ) -> Result<usize, NetError> {
        out.clear();
        if bufs.is_empty() {
            return Ok(0);
        }

        let fd = socket.as_raw_fd();
        let mut total = 0usize;

        for chunk in bufs.chunks_mut(MAX_BATCH_SIZE) {
            let n = chunk.len();
            let mut addrs = [SockAddrStorage::zeroed(); MAX_BATCH_SIZE];
            let mut iovs = [IoVec {
                iov_base: std::ptr::null_mut(),
                iov_len: 0,
            }; MAX_BATCH_SIZE];
            let mut msgs = [MmsgHdr::zeroed(); MAX_BATCH_SIZE];

            for (i, buf) in chunk.iter_mut().enumerate() {
                let slice = buf.as_mut();
                iovs[i] = IoVec {
                    iov_base: slice.as_mut_ptr().cast::<c_void>(),
                    iov_len: slice.len(),
                };
                msgs[i] = MmsgHdr {
                    msg_hdr: MsgHdr {
                        msg_name: (&raw mut addrs[i]).cast::<c_void>(),
                        msg_namelen: size_of::<SockAddrStorage>() as u32,
                        msg_iov: &raw mut iovs[i],
                        msg_iovlen: 1,
                        msg_control: std::ptr::null_mut(),
                        msg_controllen: 0,
                        msg_flags: 0,
                    },
                    msg_len: 0,
                };
            }

            let count = loop {
                // SAFETY: `fd` is an open UDP socket owned by `socket`. `msgs[..n]` references
                // live stack arrays `addrs[..n]` and `iovs[..n]`, and each `iovs[i]` points into
                // the disjoint mutable slice `chunk[i]` for the duration of this synchronous call.
                // `timeout` is NULL as permitted for non-blocking `MSG_DONTWAIT`.
                let rc = unsafe {
                    recvmmsg(
                        fd,
                        msgs.as_mut_ptr(),
                        n as c_uint,
                        MSG_DONTWAIT,
                        std::ptr::null_mut(),
                    )
                };
                if rc < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    if err.kind() == io::ErrorKind::WouldBlock || total > 0 {
                        return Ok(total);
                    }
                    return Err(NetError::Io(err));
                }
                break rc as usize;
            };

            let count = count.min(n);
            for ((msg, iov), storage) in msgs[..count]
                .iter()
                .zip(&iovs[..count])
                .zip(&addrs[..count])
            {
                let len = (msg.msg_len as usize).min(iov.iov_len);
                let Some(addr) = storage_to_socket_addr(storage, msg.msg_hdr.msg_namelen) else {
                    return Err(NetError::Io(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unsupported peer address family in recvmmsg",
                    )));
                };
                out.push((len, addr));
                total += 1;
            }

            if count < n {
                break;
            }
        }

        Ok(total)
    }

    pub(super) fn send_batch<P: AsRef<[u8]>>(
        socket: &UdpSocket,
        packets: &[(P, SocketAddr)],
    ) -> Result<usize, NetError> {
        if packets.is_empty() {
            return Ok(0);
        }

        let fd = socket.as_raw_fd();
        let mut total = 0usize;

        for chunk in packets.chunks(MAX_BATCH_SIZE) {
            let n = chunk.len();
            let mut addrs = [SockAddrStorage::zeroed(); MAX_BATCH_SIZE];
            let mut iovs = [IoVec {
                iov_base: std::ptr::null_mut(),
                iov_len: 0,
            }; MAX_BATCH_SIZE];
            let mut msgs = [MmsgHdr::zeroed(); MAX_BATCH_SIZE];

            for (i, (payload, target)) in chunk.iter().enumerate() {
                let slice = payload.as_ref();
                let (storage, namelen) = socket_addr_to_storage(*target);
                addrs[i] = storage;
                iovs[i] = IoVec {
                    // `sendmmsg` reads from `iov_base` and never mutates it.
                    iov_base: slice.as_ptr().cast_mut().cast::<c_void>(),
                    iov_len: slice.len(),
                };
                msgs[i] = MmsgHdr {
                    msg_hdr: MsgHdr {
                        msg_name: (&raw mut addrs[i]).cast::<c_void>(),
                        msg_namelen: namelen,
                        msg_iov: &raw mut iovs[i],
                        msg_iovlen: 1,
                        msg_control: std::ptr::null_mut(),
                        msg_controllen: 0,
                        msg_flags: 0,
                    },
                    msg_len: 0,
                };
            }

            let count = loop {
                // SAFETY: `fd` is an open UDP socket owned by `socket`. `msgs[..n]` points to
                // live stack arrays `addrs[..n]` and `iovs[..n]`, and each `iovs[i]` points to
                // valid read-only payload bytes in `chunk[i]` for the duration of this syscall;
                // `sendmmsg` never writes through `iov_base`.
                let rc = unsafe { sendmmsg(fd, msgs.as_mut_ptr(), n as c_uint, MSG_DONTWAIT) };
                if rc < 0 {
                    let err = io::Error::last_os_error();
                    if err.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    if err.kind() == io::ErrorKind::WouldBlock || total > 0 {
                        return Ok(total);
                    }
                    return Err(NetError::Io(err));
                }
                break rc as usize;
            };

            let count = count.min(n);
            total += count;
            if count < n {
                break;
            }
        }

        Ok(total)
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

    #[test]
    fn server_config_sets_large_socket_buffers() {
        let cfg = UdpTransportConfig::server();
        assert_eq!(cfg.recv_buffer_size, Some(SERVER_RECV_BUFFER_SIZE));
        assert_eq!(cfg.send_buffer_size, Some(SERVER_SEND_BUFFER_SIZE));
        const {
            assert!(SERVER_RECV_BUFFER_SIZE >= 4 * 1024 * 1024);
            assert!(SERVER_SEND_BUFFER_SIZE >= 4 * 1024 * 1024);
        }

        let custom = UdpTransportConfig::default().with_buffer_sizes(1024 * 1024, 2 * 1024 * 1024);
        assert_eq!(custom.recv_buffer_size, Some(1024 * 1024));
        assert_eq!(custom.send_buffer_size, Some(2 * 1024 * 1024));
    }

    #[test]
    fn loopback_send_batch_and_recv_batch_roundtrip() {
        let sender = UdpTransport::bind(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            UdpTransportConfig::server(),
        )
        .unwrap();
        let receiver = UdpTransport::bind(
            SocketAddr::from(([127, 0, 0, 1], 0)),
            UdpTransportConfig::server(),
        )
        .unwrap();

        let mut bufs = [[0u8; 64]; 16];
        let mut out = Vec::new();
        assert_eq!(receiver.recv_batch(&mut bufs, &mut out).unwrap(), 0);
        assert!(out.is_empty());

        let payloads: Vec<(Vec<u8>, SocketAddr)> = (0..12u8)
            .map(|i| {
                (
                    format!("batch-pkt-{i:02}").into_bytes(),
                    receiver.local_addr(),
                )
            })
            .collect();
        let sent = sender.send_batch(&payloads).unwrap();
        assert_eq!(sent, payloads.len());

        let mut received = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(1);
        while received.len() < payloads.len() && Instant::now() < deadline {
            let n = receiver.recv_batch(&mut bufs, &mut out).unwrap();
            assert_eq!(n, out.len());
            for (i, &(len, from)) in out.iter().enumerate() {
                assert_eq!(from, sender.local_addr());
                received.push(bufs[i][..len].to_vec());
            }
            if received.len() < payloads.len() {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        assert_eq!(received.len(), payloads.len());
        for (idx, got) in received.iter().enumerate() {
            assert_eq!(got, &payloads[idx].0);
        }

        // Also exercise the portable fallback path directly.
        let fallback_sent = sender.send_batch_fallback(&payloads[..4]).unwrap();
        assert_eq!(fallback_sent, 4);
        let mut fb_received = Vec::new();
        let fb_deadline = Instant::now() + Duration::from_secs(1);
        while fb_received.len() < 4 && Instant::now() < fb_deadline {
            let n = receiver.recv_batch_fallback(&mut bufs, &mut out).unwrap();
            for (i, &(len, from)) in out.iter().enumerate() {
                assert_eq!(from, sender.local_addr());
                fb_received.push(bufs[i][..len].to_vec());
            }
            if n == 0 {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        assert_eq!(fb_received.len(), 4);
    }

    #[cfg(all(
        target_os = "linux",
        target_pointer_width = "64",
        target_endian = "little",
        any(
            target_arch = "x86_64",
            target_arch = "aarch64",
            target_arch = "riscv64"
        )
    ))]
    #[test]
    fn linux_sockaddr_storage_roundtrips_ipv4_and_ipv6() {
        use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};

        let v4 = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(192, 0, 2, 42), 27960));
        let (st4, len4) = linux_mmsg::socket_addr_to_storage(v4);
        assert_eq!(linux_mmsg::storage_to_socket_addr(&st4, len4), Some(v4));

        let v6 = SocketAddr::V6(SocketAddrV6::new(
            Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 1),
            27961,
            0x0001_2345,
            7,
        ));
        let (st6, len6) = linux_mmsg::socket_addr_to_storage(v6);
        assert_eq!(linux_mmsg::storage_to_socket_addr(&st6, len6), Some(v6));
    }
}
