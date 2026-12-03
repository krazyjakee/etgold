//! Bounded Protocol 84 connection challenge table (`svs.challenges[MAX_CHALLENGES]`).

use std::collections::hash_map::RandomState;
use std::collections::{HashMap, VecDeque};
use std::hash::{BuildHasher, Hash, Hasher};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

/// Maximum concurrent outstanding connection challenges (`MAX_CHALLENGES` in `server.h`).
pub const MAX_CHALLENGES: usize = 1024;
/// Lifetime of an issued challenge token before expiry.
pub const CHALLENGE_TTL: Duration = Duration::from_secs(30);
/// Minimum interval between issuing fresh challenges to the same IP (anti-flood guard).
pub const CHALLENGE_MIN_INTERVAL: Duration = Duration::from_millis(200);
/// Maximum concurrent outstanding challenges permitted per source IP (spoofed-port flood guard).
const MAX_CHALLENGES_PER_IP: usize = 16;
/// Minimum interval between full-table expiration sweeps.
const PRUNE_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy)]
struct ChallengeEntry {
    challenge: i32,
    issued_at: Instant,
    connected: bool,
}

/// Bounded hash-indexed table tracking issued `getchallenge` tokens in `O(1)` amortized time
/// without unbounded allocation.
#[derive(Debug)]
pub struct ChallengeTable {
    entries: HashMap<SocketAddr, ChallengeEntry>,
    ip_counts: HashMap<IpAddr, usize>,
    /// Insertion/refresh log used for `O(1)` amortized eviction of the oldest live entry.
    eviction_order: VecDeque<(SocketAddr, Instant)>,
    last_prune: Option<Instant>,
    hash_state: RandomState,
    counter: u64,
}

impl Default for ChallengeTable {
    fn default() -> Self {
        Self::new()
    }
}

impl ChallengeTable {
    /// Create an empty challenge table bounded to [`MAX_CHALLENGES`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: HashMap::with_capacity(64),
            ip_counts: HashMap::with_capacity(64),
            eviction_order: VecDeque::with_capacity(64),
            last_prune: None,
            hash_state: RandomState::new(),
            counter: 1,
        }
    }

    /// Issue or refresh a challenge token for `addr` (`SVC_GetChallenge`).
    ///
    /// Returns `Some(challenge)` to reply with, or `None` if `addr` is rate-limited.
    pub fn issue(&mut self, addr: SocketAddr, now: Instant) -> Option<i32> {
        self.maybe_prune(now);

        // Reuse an existing slot for the exact same address, enforcing rate limit and TTL.
        if let Some(existing) = self.entries.get(&addr).copied() {
            if now.saturating_duration_since(existing.issued_at) <= CHALLENGE_TTL {
                if now.saturating_duration_since(existing.issued_at) < CHALLENGE_MIN_INTERVAL {
                    return None;
                }
                let challenge = if existing.connected {
                    self.next_challenge(addr)
                } else {
                    existing.challenge
                };
                if let Some(slot) = self.entries.get_mut(&addr) {
                    slot.challenge = challenge;
                    slot.connected = false;
                    slot.issued_at = now;
                }
                self.push_eviction(addr, now);
                return Some(challenge);
            }
            self.remove_entry(&addr);
        }

        // Prevent a single IP from filling all challenge slots via spoofed ports (`O(1)` lookup).
        let ip: IpAddr = addr.ip();
        if self.ip_counts.get(&ip).copied().unwrap_or(0) >= MAX_CHALLENGES_PER_IP {
            return None;
        }

        if self.entries.len() >= MAX_CHALLENGES {
            self.evict_oldest();
        }

        let challenge = self.next_challenge(addr);
        self.entries.insert(
            addr,
            ChallengeEntry {
                challenge,
                issued_at: now,
                connected: false,
            },
        );
        *self.ip_counts.entry(ip).or_insert(0) += 1;
        self.push_eviction(addr, now);

        Some(challenge)
    }

    /// Verify and consume a `connect` packet's `(addr, challenge)` pair (`SV_DirectConnect`).
    ///
    /// Returns `true` once if a non-expired, unconsumed matching challenge exists for `addr`.
    /// Subsequent attempts with the same token return `false` to prevent challenge replay (#66).
    pub fn verify(&mut self, addr: SocketAddr, challenge: i32, now: Instant) -> bool {
        self.maybe_prune(now);
        let expired = match self.entries.get_mut(&addr) {
            Some(entry) => {
                if now.saturating_duration_since(entry.issued_at) > CHALLENGE_TTL {
                    true
                } else if entry.challenge == challenge && !entry.connected {
                    entry.connected = true;
                    return true;
                } else {
                    return false;
                }
            }
            None => return false,
        };
        if expired {
            self.remove_entry(&addr);
        }
        false
    }

    /// Number of active challenge entries currently stored.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no challenges are currently stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn maybe_prune(&mut self, now: Instant) {
        if self
            .last_prune
            .is_some_and(|last| now.saturating_duration_since(last) < PRUNE_INTERVAL)
        {
            return;
        }
        self.prune_expired(now);
    }

    fn prune_expired(&mut self, now: Instant) {
        let ip_counts = &mut self.ip_counts;
        self.entries.retain(|addr, entry| {
            if now.saturating_duration_since(entry.issued_at) <= CHALLENGE_TTL {
                true
            } else {
                let ip = addr.ip();
                if let Some(count) = ip_counts.get_mut(&ip) {
                    *count -= 1;
                    if *count == 0 {
                        ip_counts.remove(&ip);
                    }
                }
                false
            }
        });
        self.compact_eviction_order();
        self.last_prune = Some(now);
    }

    fn remove_entry(&mut self, addr: &SocketAddr) {
        if self.entries.remove(addr).is_some() {
            let ip = addr.ip();
            if let Some(count) = self.ip_counts.get_mut(&ip) {
                *count -= 1;
                if *count == 0 {
                    self.ip_counts.remove(&ip);
                }
            }
        }
    }

    fn push_eviction(&mut self, addr: SocketAddr, issued_at: Instant) {
        self.eviction_order.push_back((addr, issued_at));
        if self.eviction_order.len() > MAX_CHALLENGES * 2 {
            self.compact_eviction_order();
        }
    }

    fn compact_eviction_order(&mut self) {
        let entries = &self.entries;
        self.eviction_order
            .retain(|(addr, ts)| entries.get(addr).is_some_and(|e| e.issued_at == *ts));
    }

    fn evict_oldest(&mut self) {
        while self.entries.len() >= MAX_CHALLENGES {
            if let Some((old_addr, old_ts)) = self.eviction_order.pop_front() {
                if self
                    .entries
                    .get(&old_addr)
                    .is_some_and(|e| e.issued_at == old_ts)
                {
                    self.remove_entry(&old_addr);
                }
            } else if let Some(&any_addr) = self.entries.keys().next() {
                self.remove_entry(&any_addr);
            } else {
                break;
            }
        }
    }

    fn next_challenge(&mut self, addr: SocketAddr) -> i32 {
        self.counter = self.counter.wrapping_add(1);
        let mut h = self.hash_state.build_hasher();
        addr.hash(&mut h);
        self.counter.hash(&mut h);
        let raw = h.finish();
        // Mix high and low halves into a non-zero 32-bit signed integer.
        let mixed = ((raw ^ (raw >> 32)) as i32) & 0x7FFF_FFFF;
        if mixed == 0 { 1 } else { mixed }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issue_verify_and_expire_challenges() {
        let mut table = ChallengeTable::new();
        let addr = SocketAddr::from(([127, 0, 0, 1], 27961));
        let t0 = Instant::now();

        let ch = table.issue(addr, t0).expect("initial challenge");
        assert_ne!(ch, 0);
        // Immediate retry is rate-limited.
        assert!(table.issue(addr, t0).is_none());
        // Retry after interval returns the same challenge.
        assert_eq!(table.issue(addr, t0 + CHALLENGE_MIN_INTERVAL), Some(ch));
        // Wrong challenge or wrong address fails verification.
        assert!(!table.verify(addr, ch.wrapping_add(1), t0 + CHALLENGE_MIN_INTERVAL));
        assert!(!table.verify(
            SocketAddr::from(([127, 0, 0, 2], 27961)),
            ch,
            t0 + CHALLENGE_MIN_INTERVAL
        ));
        // Correct pair succeeds once, then cannot be replayed.
        assert!(table.verify(addr, ch, t0 + CHALLENGE_MIN_INTERVAL));
        assert!(!table.verify(addr, ch, t0 + CHALLENGE_MIN_INTERVAL));
        // Expired unconsumed challenge fails.
        let addr2 = SocketAddr::from(([127, 0, 0, 3], 27962));
        let ch2 = table.issue(addr2, t0).expect("second challenge");
        assert!(!table.verify(addr2, ch2, t0 + CHALLENGE_TTL + Duration::from_secs(1)));
    }

    #[test]
    fn consumed_challenge_cannot_be_replayed_and_reissue_rotates_token() {
        let mut table = ChallengeTable::new();
        let addr = SocketAddr::from(([10, 0, 0, 5], 27961));
        let t0 = Instant::now();

        let ch1 = table.issue(addr, t0).expect("initial challenge");
        assert!(table.verify(addr, ch1, t0));
        // Replaying the same challenge immediately fails.
        assert!(!table.verify(addr, ch1, t0));
        // Immediate re-issue is still rate-limited.
        assert!(table.issue(addr, t0).is_none());

        // After the cooldown interval, a fresh token is issued and verifies once.
        let t1 = t0 + CHALLENGE_MIN_INTERVAL;
        let ch2 = table.issue(addr, t1).expect("rotated challenge");
        assert_ne!(ch2, ch1);
        assert!(!table.verify(addr, ch1, t1));
        assert!(table.verify(addr, ch2, t1));
        assert!(!table.verify(addr, ch2, t1));
    }

    #[test]
    fn bounded_table_enforces_per_ip_cap_evicts_oldest_and_expires_inline() {
        let mut table = ChallengeTable::new();
        let t0 = Instant::now();

        // Single IP is capped at MAX_CHALLENGES_PER_IP distinct ports.
        for port in 0..MAX_CHALLENGES_PER_IP as u16 {
            let addr = SocketAddr::from(([192, 168, 1, 10], 10_000 + port));
            assert!(table.issue(addr, t0).is_some());
        }
        assert!(
            table
                .issue(SocketAddr::from(([192, 168, 1, 10], 20_000)), t0)
                .is_none()
        );

        // Flooding past MAX_CHALLENGES across many IPs keeps size bounded and evicts oldest.
        let mut first_addr = None;
        let mut first_ch = 0;
        let mut last_addr = None;
        let mut last_ch = 0;
        for i in 0..(MAX_CHALLENGES + 200) {
            let ip = [
                10,
                ((i >> 16) & 0xff) as u8,
                ((i >> 8) & 0xff) as u8,
                (i & 0xff) as u8,
            ];
            let addr = SocketAddr::from((ip, 27960));
            let ts = t0 + Duration::from_micros(i as u64);
            let ch = table.issue(addr, ts).expect("fresh IP challenge");
            if i == 0 {
                first_addr = Some(addr);
                first_ch = ch;
            }
            last_addr = Some(addr);
            last_ch = ch;
        }
        assert_eq!(table.len(), MAX_CHALLENGES);
        let t_check = t0 + Duration::from_millis(5);
        assert!(!table.verify(first_addr.unwrap(), first_ch, t_check));
        assert!(table.verify(last_addr.unwrap(), last_ch, t_check));

        // Inline expiry rejects stale entries even within PRUNE_INTERVAL of a recent prune.
        let fresh_addr = SocketAddr::from(([198, 51, 100, 1], 27961));
        let t_issue = t0 + Duration::from_secs(50);
        let ch = table.issue(fresh_addr, t_issue).unwrap();
        // Trigger a periodic prune slightly before TTL expires.
        let t_near_ttl = t_issue + CHALLENGE_TTL - Duration::from_millis(100);
        let other_addr = SocketAddr::from(([198, 51, 100, 2], 27961));
        assert!(table.issue(other_addr, t_near_ttl).is_some());
        // Now advance 200ms (< PRUNE_INTERVAL = 1s) past TTL: `verify` must still reject inline.
        let t_just_expired = t_issue + CHALLENGE_TTL + Duration::from_millis(100);
        assert!(!table.verify(fresh_addr, ch, t_just_expired));
    }
}
