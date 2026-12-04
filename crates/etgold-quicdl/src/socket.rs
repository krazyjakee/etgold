//! quinn sockets that carry QUIC datagrams behind [`QUICDL_MAGIC`] on the game port.

use std::io::{self, IoSliceMut};
use std::net::SocketAddr;
use std::ops::Deref;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, ready};

use quinn::udp::{RecvMeta, Transmit};
use quinn::{AsyncUdpSocket, UdpPoller};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use crate::QUICDL_MAGIC;

/// Stack buffer size for outgoing QUIC datagrams and small incoming receives.
const STACK_BUF: usize = 2048;

/// Default capacity of pooled datagram buffers (covers standard Ethernet MTU & ET max packet).
pub(crate) const POOLED_DATAGRAM_CAPACITY: usize = 2048;

/// Maximum buffer capacity retained in a [`DatagramPool`] (larger jumbo buffers are dropped
/// instead of pinning oversized allocations in the free list).
const MAX_RETAINED_CAPACITY: usize = 4096;

/// A QUIC or game datagram buffer and its sender.
pub(crate) type Datagram = (Vec<u8>, SocketAddr);

/// Bounded free-list of reusable `Vec<u8>` datagram slabs.
///
/// Recycled buffers are cleared (keeping their allocation) and reused by subsequent receives,
/// eliminating per-datagram heap allocations in steady state.
#[derive(Debug)]
pub(crate) struct DatagramPool {
    free: Mutex<Vec<Vec<u8>>>,
    max_pooled: usize,
    slab_capacity: usize,
}

impl DatagramPool {
    pub(crate) fn new(max_pooled: usize, slab_capacity: usize) -> Arc<Self> {
        Arc::new(Self {
            free: Mutex::new(Vec::with_capacity(max_pooled.min(256))),
            max_pooled,
            slab_capacity,
        })
    }

    /// Acquires a pooled buffer (or allocates one if the pool is empty) and copies `data` into it.
    pub(crate) fn acquire_copy(&self, data: &[u8]) -> Vec<u8> {
        let mut buf = {
            let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
            free.pop()
        }
        .unwrap_or_else(|| Vec::with_capacity(self.slab_capacity.max(data.len())));
        buf.clear();
        buf.extend_from_slice(data);
        buf
    }

    /// Returns `buf` to the pool when within the capacity and count bounds.
    pub(crate) fn release(&self, mut buf: Vec<u8>) {
        if buf.capacity() == 0 || buf.capacity() > MAX_RETAINED_CAPACITY {
            return;
        }
        buf.clear();
        let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        if free.len() < self.max_pooled {
            free.push(buf);
        }
    }

    #[cfg(test)]
    pub(crate) fn pooled_len(&self) -> usize {
        self.free
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len()
    }
}

/// A pooled UDP datagram returned by [`crate::QuicDlServer::recv_game`].
///
/// Dereferences to `[u8]`. When dropped, the underlying buffer is returned to the server's
/// datagram pool for reuse instead of freeing it to the global allocator.
pub struct PooledDatagram {
    buf: Vec<u8>,
    pool: Arc<DatagramPool>,
}

impl PooledDatagram {
    pub(crate) fn new(buf: Vec<u8>, pool: Arc<DatagramPool>) -> Self {
        Self { buf, pool }
    }

    /// Consumes the guard and returns the underlying bytes as an owned `Vec<u8>` without
    /// returning the buffer to the pool.
    #[must_use]
    pub fn into_vec(mut self) -> Vec<u8> {
        std::mem::take(&mut self.buf)
    }
}

impl Deref for PooledDatagram {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        &self.buf
    }
}

impl AsRef<[u8]> for PooledDatagram {
    fn as_ref(&self) -> &[u8] {
        &self.buf
    }
}

impl std::fmt::Debug for PooledDatagram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.buf.iter()).finish()
    }
}

impl Drop for PooledDatagram {
    fn drop(&mut self) {
        let buf = std::mem::take(&mut self.buf);
        self.pool.release(buf);
    }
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
    let contents = transmit.contents;
    if contents.len() <= STACK_BUF - QUICDL_MAGIC.len() {
        let total = QUICDL_MAGIC.len() + contents.len();
        let mut stack = [0u8; STACK_BUF];
        stack[..QUICDL_MAGIC.len()].copy_from_slice(&QUICDL_MAGIC);
        stack[QUICDL_MAGIC.len()..total].copy_from_slice(contents);
        io.try_send_to(&stack[..total], transmit.destination)
            .map(|_| ())
    } else {
        let mut heap = Vec::with_capacity(QUICDL_MAGIC.len() + contents.len());
        heap.extend_from_slice(&QUICDL_MAGIC);
        heap.extend_from_slice(contents);
        io.try_send_to(&heap, transmit.destination).map(|_| ())
    }
}

/// Write-readiness poller backed directly by [`UdpSocket::poll_send_ready`].
#[derive(Debug)]
struct WritablePoller {
    io: Arc<UdpSocket>,
}

impl UdpPoller for WritablePoller {
    fn poll_writable(self: Pin<&mut Self>, cx: &mut Context) -> Poll<io::Result<()>> {
        self.io.poll_send_ready(cx)
    }
}

fn poller(io: &Arc<UdpSocket>) -> Pin<Box<dyn UdpPoller>> {
    Box::pin(WritablePoller { io: Arc::clone(io) })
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
        let cap = bufs.len().min(meta.len());
        if cap == 0 {
            return Poll::Ready(Ok(0));
        }
        let mut count = 0;
        let mut scratch = [0u8; STACK_BUF];
        while count < cap {
            if count == 0 {
                ready!(self.io.poll_recv_ready(cx))?;
            }
            let buf = &mut bufs[count];
            let received = if buf.len() <= STACK_BUF - QUICDL_MAGIC.len() {
                self.io.try_recv_from(&mut scratch).map(|(len, from)| {
                    let payload = scratch[..len].strip_prefix(&QUICDL_MAGIC)?;
                    let copy_len = payload.len().min(buf.len());
                    buf[..copy_len].copy_from_slice(&payload[..copy_len]);
                    Some((copy_len, from))
                })
            } else {
                self.io.try_recv_from(buf).map(|(len, from)| {
                    if !buf[..len].starts_with(&QUICDL_MAGIC) {
                        return None;
                    }
                    let payload_len = len - QUICDL_MAGIC.len();
                    buf.copy_within(QUICDL_MAGIC.len()..len, 0);
                    Some((payload_len, from))
                })
            };
            match received {
                Ok(Some((payload_len, from))) => {
                    meta[count] = recv_meta(from, payload_len);
                    count += 1;
                }
                Ok(None) => {}
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    if count > 0 {
                        break;
                    }
                }
                Err(err) if is_transient(&err) => {}
                Err(err) => {
                    if count > 0 {
                        break;
                    }
                    return Poll::Ready(Err(err));
                }
            }
        }
        Poll::Ready(Ok(count))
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
    pool: Arc<DatagramPool>,
}

impl ServerSocket {
    pub(crate) fn new(
        io: Arc<UdpSocket>,
        rx: mpsc::Receiver<Datagram>,
        pool: Arc<DatagramPool>,
    ) -> Self {
        Self {
            io,
            rx: Mutex::new(rx),
            pool,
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
            self.pool.release(data);
            *slot = recv_meta(from, len);
            filled += 1;
        }
        Poll::Ready(Ok(filled))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.io.local_addr()
    }
}

#[cfg(test)]
mod tests {
    use std::future::poll_fn;
    use std::net::Ipv4Addr;
    use std::time::Duration;

    use super::*;

    #[test]
    fn datagram_pool_reuses_slabs_and_drops_oversized_buffers() {
        let pool = DatagramPool::new(2, POOLED_DATAGRAM_CAPACITY);
        assert_eq!(pool.pooled_len(), 0);

        let first = pool.acquire_copy(b"hello");
        let ptr = first.as_ptr();
        assert_eq!(first.as_slice(), b"hello");
        assert!(first.capacity() >= POOLED_DATAGRAM_CAPACITY);
        pool.release(first);
        assert_eq!(pool.pooled_len(), 1);

        let second = pool.acquire_copy(b"world!");
        assert_eq!(second.as_slice(), b"world!");
        assert_eq!(second.as_ptr(), ptr);
        assert_eq!(pool.pooled_len(), 0);

        // Guard recycles on drop.
        {
            let guard = PooledDatagram::new(second, Arc::clone(&pool));
            assert_eq!(&*guard, b"world!");
        }
        assert_eq!(pool.pooled_len(), 1);

        // `into_vec` transfers ownership without returning to the pool.
        let taken = pool.acquire_copy(b"owned");
        let guard = PooledDatagram::new(taken, Arc::clone(&pool));
        let owned = guard.into_vec();
        assert_eq!(owned, b"owned");
        assert_eq!(pool.pooled_len(), 0);

        // Oversized jumbo buffers are dropped instead of retained.
        let jumbo = pool.acquire_copy(&vec![0xAA; MAX_RETAINED_CAPACITY + 512]);
        pool.release(jumbo);
        assert_eq!(pool.pooled_len(), 0);
    }

    #[test]
    fn send_prefixed_and_client_poll_recv_batch_multiple_datagrams() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_io()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            let sender = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let receiver_io = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let dst = receiver_io.local_addr().unwrap();
            let client = ClientSocket::new(receiver_io);

            // Queue one non-QuicDL datagram plus four valid QuicDL datagrams (stack path).
            sender
                .send_to(b"\xff\xff\xff\xffgetinfo", dst)
                .await
                .unwrap();
            for i in 0..4u8 {
                let payload = [i, 0x10 + i, 0x20 + i];
                let transmit = Transmit {
                    destination: dst,
                    ecn: None,
                    contents: &payload,
                    segment_size: None,
                    src_ip: None,
                };
                send_prefixed(&sender, &transmit).unwrap();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;

            // Small caller buffers exercise the stack scratch path (no `copy_within`).
            let mut raw = [[0u8; 64]; 8];
            let mut metas = [RecvMeta::default(); 8];
            let mut collected = Vec::new();
            let mut max_batch = 0usize;
            while collected.len() < 4 {
                let n = {
                    let mut iovs = raw.each_mut().map(|b| IoSliceMut::new(b.as_mut_slice()));
                    poll_fn(|cx| client.poll_recv(cx, &mut iovs, &mut metas))
                        .await
                        .unwrap()
                };
                max_batch = max_batch.max(n);
                for (slot, meta) in raw.iter().zip(metas.iter()).take(n) {
                    collected.push(slot[..meta.len].to_vec());
                }
            }
            assert!(max_batch > 1, "expected batched poll_recv, got {max_batch}");
            assert_eq!(
                collected,
                vec![
                    vec![0, 0x10, 0x20],
                    vec![1, 0x11, 0x21],
                    vec![2, 0x12, 0x22],
                    vec![3, 0x13, 0x23],
                ]
            );

            // Oversized payload exercises the heap fallback in `send_prefixed` and large `buf`
            // path in `ClientSocket::poll_recv`.
            let big = vec![0x5Au8; STACK_BUF + 256];
            let transmit = Transmit {
                destination: dst,
                ecn: None,
                contents: &big,
                segment_size: None,
                src_ip: None,
            };
            send_prefixed(&sender, &transmit).unwrap();
            let mut big_buf = vec![0u8; STACK_BUF + 512];
            let mut meta = [RecvMeta::default()];
            let n = {
                let mut iovs = [IoSliceMut::new(&mut big_buf)];
                poll_fn(|cx| client.poll_recv(cx, &mut iovs, &mut meta))
                    .await
                    .unwrap()
            };
            assert_eq!(n, 1);
            assert_eq!(&big_buf[..meta[0].len], big.as_slice());
        });
    }
}
