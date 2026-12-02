//! Master server heartbeats (`SV_MasterHeartbeat` / `SV_MasterShutdown`) and RCON authentication
//! (`SVC_RemoteCommand`).

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::time::{Duration, Instant};

use etgold_net::{
    DEFAULT_MASTER_HEARTBEAT, FLATLINE_HEARTBEAT, PORT_MASTER, build_master_heartbeat,
};

/// Interval between master server heartbeats (`HEARTBEAT_MSEC = 300_000` = 5 minutes).
pub const MASTER_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(300);
/// Maximum number of configured master servers (`MAX_MASTER_SERVERS = 5`).
pub const MAX_MASTER_SERVERS: usize = 5;
/// Minimum interval between RCON commands from the same IP (`SVC_RemoteCommand` 500 ms guard).
pub const RCON_MIN_INTERVAL: Duration = Duration::from_millis(500);
/// Maximum cached per-IP RCON rate-limit entries (bounds memory against IP-spoofed floods).
const MAX_RCON_TRACKED_IPS: usize = 512;

/// Schedules periodic `heartbeat EnemyTerritory-1\n` and shutdown `heartbeat flatline\n` packets.
#[derive(Debug, Clone)]
pub struct MasterManager {
    targets: Vec<SocketAddr>,
    last_heartbeat: Option<Instant>,
    heartbeat_game: String,
}

impl Default for MasterManager {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl MasterManager {
    /// Create a [`MasterManager`] targeting pre-resolved master socket addresses (capped at
    /// [`MAX_MASTER_SERVERS`]).
    #[must_use]
    pub fn new(mut targets: Vec<SocketAddr>) -> Self {
        targets.truncate(MAX_MASTER_SERVERS);
        Self {
            targets,
            last_heartbeat: None,
            heartbeat_game: DEFAULT_MASTER_HEARTBEAT.to_owned(),
        }
    }

    /// Resolve configured `sv_master1..5` hostname strings (defaulting port to [`PORT_MASTER`]).
    #[must_use]
    pub fn from_hostnames(hosts: &[String]) -> Self {
        let mut resolved = Vec::new();
        for host in hosts.iter().take(MAX_MASTER_SERVERS) {
            let trimmed = host.trim();
            if trimmed.is_empty() {
                continue;
            }
            let addr_spec = if trimmed.contains(':') {
                trimmed.to_owned()
            } else {
                format!("{trimmed}:{PORT_MASTER}")
            };
            match addr_spec.to_socket_addrs() {
                Ok(mut addrs) => {
                    if let Some(first) = addrs.next() {
                        resolved.push(first);
                    }
                }
                Err(err) => {
                    tracing::warn!(host = trimmed, %err, "failed to resolve master server");
                }
            }
        }
        Self::new(resolved)
    }

    /// Configured master server socket addresses.
    #[must_use]
    pub fn targets(&self) -> &[SocketAddr] {
        &self.targets
    }

    /// Force the next [`Self::poll_due`] call to send an immediate heartbeat (e.g. on map load).
    pub fn request_immediate_heartbeat(&mut self) {
        self.last_heartbeat = None;
    }

    /// Return due `(target, packet)` pairs to transmit at `now`.
    pub fn poll_due(&mut self, now: Instant) -> Vec<(SocketAddr, Vec<u8>)> {
        if self.targets.is_empty() {
            return Vec::new();
        }
        let due = self
            .last_heartbeat
            .is_none_or(|prev| now.saturating_duration_since(prev) >= MASTER_HEARTBEAT_INTERVAL);
        if !due {
            return Vec::new();
        }
        self.last_heartbeat = Some(now);
        let pkt = build_master_heartbeat(&self.heartbeat_game);
        self.targets
            .iter()
            .map(|&addr| (addr, pkt.clone()))
            .collect()
    }

    /// Build `heartbeat flatline\n` packets for every configured master on clean server shutdown.
    #[must_use]
    pub fn build_shutdown_packets(&self) -> Vec<(SocketAddr, Vec<u8>)> {
        if self.targets.is_empty() {
            return Vec::new();
        }
        let pkt = build_master_heartbeat(FLATLINE_HEARTBEAT);
        self.targets
            .iter()
            .map(|&addr| (addr, pkt.clone()))
            .collect()
    }
}

/// RCON authentication verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RconVerdict {
    /// Authorized; execute the command.
    Allowed,
    /// Rate-limited; drop silently without replying.
    RateLimited,
    /// Denied; reply with the given OOB `print` message.
    Denied(&'static str),
}

/// Constant-time password validator and per-IP rate limiter for OOB `rcon` packets.
#[derive(Debug, Default)]
pub struct RconGuard {
    last_attempt_by_ip: HashMap<IpAddr, Instant>,
}

impl RconGuard {
    /// Create a new [`RconGuard`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Validate an incoming RCON request from `ip`.
    pub fn check(
        &mut self,
        ip: IpAddr,
        configured_password: &str,
        provided_password: &str,
        now: Instant,
    ) -> RconVerdict {
        if let Some(&prev) = self.last_attempt_by_ip.get(&ip)
            && now.saturating_duration_since(prev) < RCON_MIN_INTERVAL
        {
            return RconVerdict::RateLimited;
        }
        if self.last_attempt_by_ip.len() >= MAX_RCON_TRACKED_IPS
            && !self.last_attempt_by_ip.contains_key(&ip)
        {
            self.last_attempt_by_ip
                .retain(|_, ts| now.saturating_duration_since(*ts) < RCON_MIN_INTERVAL * 4);
            if self.last_attempt_by_ip.len() >= MAX_RCON_TRACKED_IPS {
                self.last_attempt_by_ip.clear();
            }
        }
        self.last_attempt_by_ip.insert(ip, now);

        if configured_password.is_empty() {
            return RconVerdict::Denied("No rconpassword set on the server.\n");
        }
        if constant_time_eq(configured_password.as_bytes(), provided_password.as_bytes()) {
            RconVerdict::Allowed
        } else {
            RconVerdict::Denied("Bad rconpassword.\n")
        }
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let len_diff = a.len() ^ b.len();
    let max_len = a.len().max(b.len());
    let mut diff = len_diff;
    for i in 0..max_len {
        let ab = a.get(i).copied().unwrap_or(0);
        let bb = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(ab ^ bb);
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn master_heartbeats_and_flatline_packets() {
        let m1 = SocketAddr::from(([127, 0, 0, 1], 27950));
        let mut mgr = MasterManager::new(vec![m1]);
        let t0 = Instant::now();

        let first = mgr.poll_due(t0);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].0, m1);
        assert_eq!(first[0].1, b"\xff\xff\xff\xffheartbeat EnemyTerritory-1\n");

        // Not due again immediately.
        assert!(mgr.poll_due(t0 + Duration::from_secs(60)).is_empty());
        // Due after MASTER_HEARTBEAT_INTERVAL.
        assert_eq!(mgr.poll_due(t0 + MASTER_HEARTBEAT_INTERVAL).len(), 1);

        let flat = mgr.build_shutdown_packets();
        assert_eq!(flat.len(), 1);
        assert_eq!(flat[0].1, b"\xff\xff\xff\xffheartbeat flatline\n");
    }

    #[test]
    fn rcon_guard_enforces_password_and_rate_limit() {
        let mut guard = RconGuard::new();
        let ip = IpAddr::from([127, 0, 0, 1]);
        let t0 = Instant::now();

        assert_eq!(
            guard.check(ip, "", "pw", t0),
            RconVerdict::Denied("No rconpassword set on the server.\n")
        );
        assert_eq!(
            guard.check(ip, "secret", "secret", t0),
            RconVerdict::RateLimited
        );
        assert_eq!(
            guard.check(ip, "secret", "wrong", t0 + RCON_MIN_INTERVAL),
            RconVerdict::Denied("Bad rconpassword.\n")
        );
        assert_eq!(
            guard.check(ip, "secret", "secret", t0 + RCON_MIN_INTERVAL * 2),
            RconVerdict::Allowed
        );
    }
}
