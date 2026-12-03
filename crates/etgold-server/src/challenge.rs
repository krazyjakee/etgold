//! Bounded Protocol 84 connection challenge table (`svs.challenges[MAX_CHALLENGES]`).

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hash, Hasher};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

/// Maximum concurrent outstanding connection challenges (`MAX_CHALLENGES` in `server.h`).
pub const MAX_CHALLENGES: usize = 1024;
/// Lifetime of an issued challenge token before expiry.
pub const CHALLENGE_TTL: Duration = Duration::from_secs(30);
/// Minimum interval between issuing fresh challenges to the same IP (anti-flood guard).
pub const CHALLENGE_MIN_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, Copy)]
struct ChallengeEntry {
    addr: SocketAddr,
    challenge: i32,
    issued_at: Instant,
    connected: bool,
}

/// Bounded ring-like table tracking issued `getchallenge` tokens without unbounded allocation.
#[derive(Debug)]
pub struct ChallengeTable {
    entries: Vec<ChallengeEntry>,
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
            entries: Vec::with_capacity(64),
            hash_state: RandomState::new(),
            counter: 1,
        }
    }

    /// Issue or refresh a challenge token for `addr` (`SVC_GetChallenge`).
    ///
    /// Returns `Some(challenge)` to reply with, or `None` if `addr` is rate-limited.
    pub fn issue(&mut self, addr: SocketAddr, now: Instant) -> Option<i32> {
        self.prune_expired(now);

        // Reuse an existing slot for the exact same address, enforcing rate limit.
        if let Some(idx) = self.entries.iter().position(|e| e.addr == addr) {
            if now.saturating_duration_since(self.entries[idx].issued_at) < CHALLENGE_MIN_INTERVAL {
                return None;
            }
            if self.entries[idx].connected {
                let fresh = self.next_challenge(addr);
                self.entries[idx].challenge = fresh;
                self.entries[idx].connected = false;
            }
            self.entries[idx].issued_at = now;
            return Some(self.entries[idx].challenge);
        }

        // Prevent a single IP from filling all challenge slots via spoofed ports.
        let ip: IpAddr = addr.ip();
        let ip_count = self.entries.iter().filter(|e| e.addr.ip() == ip).count();
        if ip_count >= 16 {
            return None;
        }

        let challenge = self.next_challenge(addr);
        let new_entry = ChallengeEntry {
            addr,
            challenge,
            issued_at: now,
            connected: false,
        };

        if self.entries.len() < MAX_CHALLENGES {
            self.entries.push(new_entry);
        } else if let Some((oldest_idx, _)) = self
            .entries
            .iter()
            .enumerate()
            .min_by_key(|(_, e)| e.issued_at)
        {
            self.entries[oldest_idx] = new_entry;
        }

        Some(challenge)
    }

    /// Verify and consume a `connect` packet's `(addr, challenge)` pair (`SV_DirectConnect`).
    ///
    /// Returns `true` once if a non-expired, unconsumed matching challenge exists for `addr`.
    /// Subsequent attempts with the same token return `false` to prevent challenge replay (#66).
    pub fn verify(&mut self, addr: SocketAddr, challenge: i32, now: Instant) -> bool {
        self.prune_expired(now);
        if let Some(entry) = self
            .entries
            .iter_mut()
            .find(|e| e.addr == addr && e.challenge == challenge && !e.connected)
        {
            entry.connected = true;
            true
        } else {
            false
        }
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

    fn prune_expired(&mut self, now: Instant) {
        self.entries
            .retain(|e| now.saturating_duration_since(e.issued_at) <= CHALLENGE_TTL);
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
}
