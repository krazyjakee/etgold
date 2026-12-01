//! UDP impairment proxy built on `etgold_net::netsim`.

use super::*;

/// Impairment counters of a [`NetsimProxy`].
#[derive(Debug, Default, Clone, Copy)]
pub struct ProxyStats {
    pub forwarded: u64,
    pub dropped: u64,
    pub reordered: u64,
    /// Server -> client fragments delivered before an earlier fragment of the same message.
    pub fragments_reordered: u64,
}

/// How a [`NetsimProxy`] delivers the server -> client fragments of one netchan message.
///
/// Q3 / ET netchan drops any packet whose sequence is not newer than the last one accepted and
/// cannot reassemble fragments that arrive out of order, so a fragmented message (the
/// gamestate) is only deliverable if nothing overtakes its fragments.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FragmentOrder {
    /// Fragments share one jitter draw, queue FIFO behind everything already scheduled and
    /// nothing overtakes them; independent single-datagram messages (snapshots) still reorder.
    Preserve,
    /// The fragments of the first `n` fragmented messages are delivered in reverse order (the
    /// client must drop them without delivering a corrupt message and recover through the
    /// server's dropped-gamestate retransmission); later ones are preserved.
    ReverseFirst(usize),
    /// Every fragment gets its own jitter draw and no ordering barrier: fragments reorder
    /// freely, which can leave a large message undeliverable.
    Jitter,
}

/// [`NetsimProxy`] impairments.
#[derive(Debug, Clone, Copy)]
pub struct NetsimConfig {
    /// Loss percentage in each direction.
    pub loss_percent: u32,
    /// Base one-way latency.
    pub base: Duration,
    /// Maximum extra random latency (reorders packets).
    pub jitter: Duration,
    /// Loss / jitter RNG seed.
    pub seed: u64,
    /// Server -> client fragment handling.
    pub fragment_order: FragmentOrder,
}

/// Bidirectional UDP proxy between the client and `etlded` applying `netsim::PacketSimulator`
/// loss plus latency with random jitter (which reorders packets).
pub struct NetsimProxy {
    /// Address the client connects to.
    pub addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<ProxyStats>>,
}

pub(super) type Queue = BinaryHeap<Reverse<(Instant, u64, Vec<u8>)>>;

/// `(sequence header, fragment_start, fragment_length)` of a server -> client netchan
/// fragment (`FRAGMENT_BIT` set, not connectionless); `None` for anything else.
fn fragment_header(datagram: &[u8]) -> Option<(i32, u16, u16)> {
    let b = datagram.get(..8)?;
    let header = i32::from_le_bytes([b[0], b[1], b[2], b[3]]);
    if header == -1 || header >= 0 {
        return None;
    }
    Some((
        header,
        u16::from_le_bytes([b[4], b[5]]),
        u16::from_le_bytes([b[6], b[7]]),
    ))
}

/// Downstream ordering constraints of [`FragmentOrder::Preserve`].
#[derive(Default)]
struct DownOrder {
    /// Latest scheduled downstream delivery.
    last_due: Option<Instant>,
    /// Latest scheduled netchan fragment: nothing may overtake it.
    frag_barrier: Option<Instant>,
}

impl DownOrder {
    /// Delivery time of a datagram drawn for `due`: never before the last fragment, and a
    /// fragment never before anything already scheduled.
    fn due(&mut self, mut due: Instant, fragment: bool) -> Instant {
        if let Some(barrier) = self.frag_barrier {
            due = due.max(barrier);
        }
        if fragment {
            if let Some(last) = self.last_due {
                due = due.max(last);
            }
            self.frag_barrier = Some(due);
        }
        self.last_due = Some(self.last_due.map_or(due, |l| l.max(due)));
        due
    }
}

impl NetsimProxy {
    /// Start proxying to `server`, keeping netchan fragments in order
    /// ([`FragmentOrder::Preserve`]).
    pub fn start(
        server: SocketAddr,
        loss_percent: u32,
        base: Duration,
        jitter: Duration,
        seed: u64,
    ) -> Self {
        Self::start_with(
            server,
            NetsimConfig {
                loss_percent,
                base,
                jitter,
                seed,
                fragment_order: FragmentOrder::Preserve,
            },
        )
    }

    /// Start proxying to `server` with `cfg`.
    pub fn start_with(server: SocketAddr, cfg: NetsimConfig) -> Self {
        let NetsimConfig {
            loss_percent,
            base,
            jitter,
            seed,
            fragment_order,
        } = cfg;
        let front = UdpSocket::bind("127.0.0.1:0").expect("bind proxy front");
        let back = UdpSocket::bind("127.0.0.1:0").expect("bind proxy back");
        front.set_nonblocking(true).expect("nonblocking");
        back.set_nonblocking(true).expect("nonblocking");
        let addr = front.local_addr().expect("proxy addr");
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            let mut stats = ProxyStats::default();
            let mut up = PacketSimulator::with_seed(loss_percent, Duration::ZERO, seed);
            let mut down =
                PacketSimulator::with_seed(loss_percent, Duration::ZERO, seed ^ 0x9e37_79b9);
            let mut rng = seed | 1;
            let mut jitter_ms = move || {
                rng ^= rng << 13;
                rng ^= rng >> 7;
                rng ^= rng << 17;
                let j = u64::try_from(jitter.as_millis()).unwrap_or(0);
                if j == 0 { 0 } else { rng % (j + 1) }
            };
            let mut to_server: Queue = BinaryHeap::new();
            let mut to_client: Queue = BinaryHeap::new();
            let (mut seq, mut last_up, mut last_down) = (0u64, 0u64, 0u64);
            let mut order = DownOrder::default();
            // `FragmentOrder::ReverseFirst`: messages still to reverse and the held fragments of
            // the one being reversed.
            let mut reverse_left = match fragment_order {
                FragmentOrder::ReverseFirst(n) => n,
                FragmentOrder::Preserve | FragmentOrder::Jitter => 0,
            };
            let mut held: Vec<Vec<u8>> = Vec::new();
            // Last delivered fragment `(sequence header, fragment_start)`.
            let mut last_fragment: Option<(i32, u16)> = None;
            let mut client: Option<SocketAddr> = None;
            let mut buf = vec![0u8; 65_536];
            while !stop_flag.load(Ordering::Relaxed) {
                let now = Instant::now();
                // One jitter draw per direction per poll: datagrams that arrive back to back
                // (the fragments of one large netchan message such as the gamestate) keep
                // their order. Q3 netchan cannot reassemble reordered fragments, so per-datagram
                // jitter made the gamestate undeliverable (stuck in CA_CONNECTED while ~1000
                // single-datagram snapshots got through); separate messages still reorder.
                let up_jitter = Duration::from_millis(jitter_ms());
                let down_jitter = Duration::from_millis(jitter_ms());
                while let Ok((n, from)) = front.recv_from(&mut buf) {
                    client = Some(from);
                    if up.submit(&buf[..n], server, now) == SimVerdict::Drop {
                        stats.dropped += 1;
                    } else {
                        seq += 1;
                        let due = now + base + up_jitter;
                        to_server.push(Reverse((due, seq, buf[..n].to_vec())));
                    }
                }
                while let Ok((n, _)) = back.recv_from(&mut buf) {
                    let Some(c) = client else { continue };
                    if down.submit(&buf[..n], c, now) == SimVerdict::Drop {
                        stats.dropped += 1;
                        continue;
                    }
                    let fragment = fragment_header(&buf[..n]);
                    if fragment_order == FragmentOrder::Jitter {
                        // No barrier: every datagram (fragment or not) jitters on its own.
                        seq += 1;
                        let due = now + base + Duration::from_millis(jitter_ms());
                        to_client.push(Reverse((due, seq, buf[..n].to_vec())));
                        continue;
                    }
                    if reverse_left > 0
                        && let Some((header, _, len)) = fragment
                    {
                        // A fragment of a newer message while an older one is still held (its
                        // last fragment was lost): that message is gone, start over.
                        if held
                            .first()
                            .and_then(|h| fragment_header(h))
                            .is_some_and(|(h, ..)| h != header)
                        {
                            held.clear();
                        }
                        held.push(buf[..n].to_vec());
                        if usize::from(len) < etgold_net::FRAGMENT_SIZE {
                            // Last fragment: deliver the whole message back to front.
                            reverse_left -= 1;
                            let due = order.due(now + base + down_jitter, true);
                            for data in held.drain(..).rev() {
                                seq += 1;
                                to_client.push(Reverse((due, seq, data)));
                            }
                        }
                        continue;
                    }
                    seq += 1;
                    let due = order.due(now + base + down_jitter, fragment.is_some());
                    to_client.push(Reverse((due, seq, buf[..n].to_vec())));
                }
                while to_server
                    .peek()
                    .is_some_and(|Reverse((due, _, _))| *due <= now)
                {
                    let Reverse((_, s, data)) = to_server.pop().expect("peeked");
                    if s < last_up {
                        stats.reordered += 1;
                    }
                    last_up = last_up.max(s);
                    let _ = back.send_to(&data, server);
                    stats.forwarded += 1;
                }
                if let Some(c) = client {
                    while to_client
                        .peek()
                        .is_some_and(|Reverse((due, _, _))| *due <= now)
                    {
                        let Reverse((_, s, data)) = to_client.pop().expect("peeked");
                        if s < last_down {
                            stats.reordered += 1;
                        }
                        last_down = last_down.max(s);
                        if let Some((header, start, _)) = fragment_header(&data) {
                            if last_fragment.is_some_and(|(h, st)| h == header && start < st) {
                                stats.fragments_reordered += 1;
                            }
                            last_fragment = Some((header, start));
                        }
                        let _ = front.send_to(&data, c);
                        stats.forwarded += 1;
                    }
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            stats
        });
        Self {
            addr,
            stop,
            handle: Some(handle),
        }
    }

    /// Stop the proxy and return its counters.
    pub fn finish(mut self) -> ProxyStats {
        self.stop.store(true, Ordering::Relaxed);
        self.handle
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default()
    }
}

impl Drop for NetsimProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
