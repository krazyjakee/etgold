//! quinn sockets that carry QUIC datagrams behind [`QUICDL_MAGIC`] on the game port.

use std::future::Future;
use std::io::{self, IoSliceMut};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};

use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use crate::QUICDL_MAGIC;

/// A QUIC datagram (without the magic) and its sender.
pub(crate) type Datagram = (Vec<u8>, SocketAddr);

/// `QUICDL_MAGIC` + `contents`.
fn prefixed(contents: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(QUICDL_MAGIC.len() + contents.len());
    out.extend_from_slice(&QUICDL_MAGIC);
    out.extend_from_slice(contents);
    out
}

/// Errors a UDP receive reports for an earlier send (Windows ICMP port unreachable) or a signal.
pub(crate) fn is_transient(err: &io::Error) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::Interrupted
    )
}

fn send_prefixed(io: &UdpSocket, transmit: &Transmit) -> io::Result<()> {
    // `max_transmit_segments` is 1, so a transmit is always a single datagram.
    io.try_send_to(&prefixed(transmit.contents), transmit.destination)
        .map(|_| ())
}

/// Write-readiness poller; each poller owns its own waiter on the shared socket.
struct WritablePoller {
    io: Arc<UdpSocket>,
    pending: Option<Pin<Box<dyn Future<Output = io::Result<()>> + Send + Sync>>>,
}

impl std::fmt::Debug for WritablePoller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WritablePoller").finish_non_exhaustive()
    }
}

impl UdpPoller for WritablePoller {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let io = Arc::clone(&this.io);
        let pending = this
            .pending
            .get_or_insert_with(|| Box::pin(async move { io.writable().await }));
        let result = pending.as_mut().poll(cx);
        if result.is_ready() {
            this.pending = None;
        }
        result
    }
}

fn poller(io: &Arc<UdpSocket>) -> Pin<Box<dyn UdpPoller>> {
    Box::pin(WritablePoller {
        io: Arc::clone(io),
        pending: None,
    })
}

fn recv_meta(addr: SocketAddr, len: usize) -> RecvMeta {
    RecvMeta {
        addr,
        len,
        stride: len,
        ecn: None,
        dst_ip: None,
    }
}

/// Client socket: its own ephemeral UDP port; adds the magic on send and drops anything without
/// it on receive.
#[derive(Debug)]
pub(crate) struct ClientSocket {
    io: Arc<UdpSocket>,
}

impl ClientSocket {
    pub(crate) fn new(io: UdpSocket) -> Self {
        Self { io: Arc::new(io) }
    }
}

impl AsyncUdpSocket for ClientSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        poller(&self.io)
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        send_prefixed(&self.io, transmit)
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let (Some(buf), Some(slot)) = (bufs.first_mut(), meta.first_mut()) else {
            return Poll::Ready(Ok(0));
        };
        loop {
            ready!(self.io.poll_recv_ready(cx))?;
            match self.io.try_recv_from(buf) {
                Ok((len, from)) => {
                    if len < QUICDL_MAGIC.len() || buf[..QUICDL_MAGIC.len()] != QUICDL_MAGIC {
                        continue;
                    }
                    buf.copy_within(QUICDL_MAGIC.len()..len, 0);
                    *slot = recv_meta(from, len - QUICDL_MAGIC.len());
                    return Poll::Ready(Ok(1));
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock || is_transient(&err) => {}
                Err(err) => return Poll::Ready(Err(err)),
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.io.local_addr()
    }
}

/// Server socket: sends on the shared game socket; receives the datagrams the game loop or the
/// router handed over (magic already stripped).
#[derive(Debug)]
pub(crate) struct ServerSocket {
    io: Arc<UdpSocket>,
    rx: Mutex<mpsc::Receiver<Datagram>>,
}

impl ServerSocket {
    pub(crate) fn new(io: Arc<UdpSocket>, rx: mpsc::Receiver<Datagram>) -> Self {
        Self {
            io,
            rx: Mutex::new(rx),
        }
    }
}

impl AsyncUdpSocket for ServerSocket {
    fn create_io_poller(self: Arc<Self>) -> Pin<Box<dyn UdpPoller>> {
        poller(&self.io)
    }

    fn try_send(&self, transmit: &Transmit) -> io::Result<()> {
        send_prefixed(&self.io, transmit)
    }

    fn poll_recv(
        &self,
        cx: &mut Context,
        bufs: &mut [IoSliceMut<'_>],
        meta: &mut [RecvMeta],
    ) -> Poll<io::Result<usize>> {
        let mut rx = self.rx.lock().unwrap_or_else(PoisonError::into_inner);
        let mut filled = 0;
        for (buf, slot) in bufs.iter_mut().zip(meta.iter_mut()) {
            let next = if filled == 0 {
                match rx.poll_recv(cx) {
                    Poll::Ready(Some(datagram)) => datagram,
                    Poll::Ready(None) => {
                        return Poll::Ready(Err(io::Error::new(
                            io::ErrorKind::BrokenPipe,
                            "QuicDL datagram feed closed",
                        )));
                    }
                    Poll::Pending => return Poll::Pending,
                }
            } else {
                match rx.try_recv() {
                    Ok(datagram) => datagram,
                    Err(_) => break,
                }
            };
            let (data, from) = next;
            let len = data.len().min(buf.len());
            buf[..len].copy_from_slice(&data[..len]);
            *slot = recv_meta(from, len);
            filled += 1;
        }
        Poll::Ready(Ok(filled))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.io.local_addr()
    }
}
