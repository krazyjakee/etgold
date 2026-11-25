//! Simulated outgoing packet loss and delay (`cl_packetloss` / `cl_packetdelay`, `NET_SendPacket`
//! in `qcommon/net_chan.c`) for testing lag handling without a real bad network.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use crate::entropy::{XorShift64, random_u64};

/// Outgoing packet loss / delay simulator.
#[derive(Debug, Clone)]
pub struct PacketSimulator {
    loss_percent: u32,
    delay: Duration,
    queue: VecDeque<(Instant, Vec<u8>, SocketAddr)>,
    rng: XorShift64,
}

impl Default for PacketSimulator {
    fn default() -> Self {
        Self::new(0, Duration::ZERO)
    }
}

/// What to do with an outgoing datagram.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimVerdict {
    /// Send immediately.
    Send,
    /// Dropped (`cl_packetloss`).
    Drop,
    /// Queued until the delay elapses (`cl_packetdelay`).
    Delayed,
}

impl PacketSimulator {
    /// `loss_percent` (`cl_packetloss`, 0..=100) and `delay` (`cl_packetdelay`).
    #[must_use]
    pub fn new(loss_percent: u32, delay: Duration) -> Self {
        Self::with_seed(loss_percent, delay, random_u64())
    }

    /// Deterministic simulator for tests.
    #[must_use]
    pub fn with_seed(loss_percent: u32, delay: Duration, seed: u64) -> Self {
        Self {
            loss_percent: loss_percent.min(100),
            delay,
            queue: VecDeque::new(),
            rng: XorShift64::new(seed),
        }
    }

    /// Update settings (`cl_packetloss` / `cl_packetdelay` changed).
    pub fn configure(&mut self, loss_percent: u32, delay: Duration) {
        self.loss_percent = loss_percent.min(100);
        self.delay = delay;
    }

    /// `true` when neither loss nor delay is configured and nothing is queued.
    #[must_use]
    pub fn is_passthrough(&self) -> bool {
        self.loss_percent == 0 && self.delay.is_zero() && self.queue.is_empty()
    }

    /// Number of delayed packets waiting.
    #[must_use]
    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// Decide the fate of an outgoing datagram; delayed packets are retained internally.
    pub fn submit(&mut self, data: &[u8], to: SocketAddr, now: Instant) -> SimVerdict {
        if self.loss_percent > 0 && self.rng.next_unit() * 100.0 <= f64::from(self.loss_percent) {
            return SimVerdict::Drop;
        }
        if self.delay.is_zero() {
            return SimVerdict::Send;
        }
        self.queue.push_back((now, data.to_vec(), to));
        SimVerdict::Delayed
    }

    /// Pop all packets whose delay has elapsed by `now`, oldest first.
    pub fn take_due(&mut self, now: Instant) -> Vec<(Vec<u8>, SocketAddr)> {
        let mut due = Vec::new();
        while let Some((queued_at, _, _)) = self.queue.front() {
            if now.saturating_duration_since(*queued_at) < self.delay {
                break;
            }
            if let Some((_, data, to)) = self.queue.pop_front() {
                due.push((data, to));
            }
        }
        due
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr() -> SocketAddr {
        SocketAddr::from(([127, 0, 0, 1], 27960))
    }

    #[test]
    fn passthrough_and_full_loss() {
        let now = Instant::now();
        let mut sim = PacketSimulator::with_seed(0, Duration::ZERO, 1);
        assert!(sim.is_passthrough());
        assert_eq!(sim.submit(b"x", addr(), now), SimVerdict::Send);

        sim.configure(100, Duration::ZERO);
        for _ in 0..100 {
            assert_eq!(sim.submit(b"x", addr(), now), SimVerdict::Drop);
        }
    }

    #[test]
    fn partial_loss_is_roughly_proportional() {
        let now = Instant::now();
        let mut sim = PacketSimulator::with_seed(25, Duration::ZERO, 7);
        let dropped = (0..10_000)
            .filter(|_| sim.submit(b"x", addr(), now) == SimVerdict::Drop)
            .count();
        assert!((2_000..3_000).contains(&dropped), "{dropped}");
    }

    #[test]
    fn delayed_packets_release_in_order_after_delay() {
        let t0 = Instant::now();
        let mut sim = PacketSimulator::with_seed(0, Duration::from_millis(100), 3);
        assert_eq!(sim.submit(b"a", addr(), t0), SimVerdict::Delayed);
        assert_eq!(
            sim.submit(b"b", addr(), t0 + Duration::from_millis(30)),
            SimVerdict::Delayed
        );
        assert!(sim.take_due(t0 + Duration::from_millis(99)).is_empty());
        let due = sim.take_due(t0 + Duration::from_millis(100));
        assert_eq!(due, vec![(b"a".to_vec(), addr())]);
        let due = sim.take_due(t0 + Duration::from_millis(200));
        assert_eq!(due, vec![(b"b".to_vec(), addr())]);
        assert_eq!(sim.queued(), 0);
    }
}
