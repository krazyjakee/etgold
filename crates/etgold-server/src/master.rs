//! Master server heartbeats (`SV_MasterHeartbeat` / `SV_MasterShutdown`), RCON authentication
//! (`SVC_RemoteCommand`), and bounded OOB browser-query rate limiting.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::{Duration, Instant};

use etgold_net::{
    DEFAULT_MASTER_HEARTBEAT, FLATLINE_HEARTBEAT, PORT_MASTER, build_master_heartbeat,
};

/// Interval between master server heartbeats (`HEARTBEAT_MSEC = 300_000` = 5 minutes).
pub const MASTER_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(300);
/// Minimum interval before retrying a failed asynchronous master DNS lookup.
pub const MASTER_DNS_RETRY_INTERVAL: Duration = Duration::from_secs(30);
/// Interval for refreshing resolved master hostnames asynchronously.
pub const MASTER_DNS_REFRESH_INTERVAL: Duration = Duration::from_secs(1800);
/// Maximum number of configured master servers (`MAX_MASTER_SERVERS = 5`).
pub const MAX_MASTER_SERVERS: usize = 5;
/// Minimum interval between RCON commands from the same IP (`SVC_RemoteCommand` 500 ms guard).
pub const RCON_MIN_INTERVAL: Duration = Duration::from_millis(500);
/// Maximum exponential failure backoff duration for repeated bad RCON attempts from one IP.
pub const RCON_MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Maximum cached per-IP RCON rate-limit entries (bounds memory against IP-spoofed floods).
const MAX_RCON_TRACKED_IPS: usize = 512;
/// Default sliding window for per-IP `getinfo` / `getstatus` OOB query throttling.
pub const OOB_QUERY_WINDOW: Duration = Duration::from_secs(1);
/// Default maximum `getinfo` / `getstatus` queries answered per IP per [`OOB_QUERY_WINDOW`].
pub const OOB_QUERY_MAX_PER_WINDOW: u32 = 4;
/// Default maximum tracked IPs in [`OobQueryLimiter`].
pub const MAX_OOB_QUERY_TRACKED_IPS: usize = 1024;
/// Default maximum total OOB replies allowed per second across all source IPs.
pub const MAX_GLOBAL_OOB_QUERIES_PER_SEC: f64 = 200.0;

/// Parsed master server target from a `sv_master1..5` cvar value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MasterTargetSpec {
    /// Already-resolved IPv4/IPv6 socket address (no DNS lookup required).
    Socket(SocketAddr),
    /// `host:port` string resolved asynchronously on a background thread.
    HostPort(String),
}

/// Parse a `sv_master1..5` string cleanly, recognizing bare IPv4/IPv6 literals before splitting
/// `host:port` so bare IPv6 addresses like `"2001:db8::1"` get [`PORT_MASTER`] appended instead
/// of failing (`#69`).
#[must_use]
pub fn parse_master_target_spec(raw: &str) -> Option<MasterTargetSpec> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    // 1. Exact socket address (`1.2.3.4:27950` or `[2001:db8::1]:27950`).
    if let Ok(sock) = trimmed.parse::<SocketAddr>() {
        return Some(MasterTargetSpec::Socket(sock));
    }
    // 2. Bare IPv4 or IPv6 literal (`1.2.3.4`, `2001:db8::1`, `::1`).
    if let Ok(ip) = trimmed.parse::<IpAddr>() {
        return Some(MasterTargetSpec::Socket(SocketAddr::new(ip, PORT_MASTER)));
    }
    // 3. Bracketed IPv6 literal without port (`[2001:db8::1]`).
    if let Some(inner) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']'))
        && let Ok(ip) = inner.parse::<IpAddr>()
    {
        return Some(MasterTargetSpec::Socket(SocketAddr::new(ip, PORT_MASTER)));
    }
    // 4. Hostname with explicit `:port`.
    if let Some((host, port_str)) = trimmed.rsplit_once(':')
        && !host.is_empty()
        && !host.contains(':')
        && port_str.parse::<u16>().is_ok()
    {
        return Some(MasterTargetSpec::HostPort(trimmed.to_owned()));
    }
    if trimmed.contains(':') {
        return None;
    }
    Some(MasterTargetSpec::HostPort(format!(
        "{trimmed}:{PORT_MASTER}"
    )))
}

#[derive(Debug, Clone)]
struct MasterSlot {
    spec: MasterTargetSpec,
    resolved: Option<SocketAddr>,
    generation: u64,
    last_resolve_attempt: Option<Instant>,
    last_resolved_at: Option<Instant>,
    resolving: bool,
}

#[derive(Debug)]
struct DnsResolveResult {
    slot_idx: usize,
    generation: u64,
    host_port: String,
    result: Result<SocketAddr, String>,
}

/// Schedules periodic `heartbeat EnemyTerritory-1\n` and shutdown `heartbeat flatline\n` packets
/// across the 5 canonical `sv_master1..5` slots when `dedicated == 2`, resolving hostnames
/// asynchronously on a background thread without blocking startup or the tick loop (#67, #69).
#[derive(Debug)]
pub struct MasterManager {
    slots: [Option<MasterSlot>; MAX_MASTER_SERVERS],
    targets: Vec<SocketAddr>,
    dedicated: u8,
    last_heartbeat: Option<Instant>,
    heartbeat_game: String,
    dns_tx: Sender<DnsResolveResult>,
    dns_rx: Receiver<DnsResolveResult>,
    next_generation: u64,
}

impl Default for MasterManager {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}

impl MasterManager {
    /// Create a [`MasterManager`] targeting pre-resolved master socket addresses (capped at
    /// [`MAX_MASTER_SERVERS`]) with `dedicated = 2`.
    #[must_use]
    pub fn new(mut targets: Vec<SocketAddr>) -> Self {
        targets.truncate(MAX_MASTER_SERVERS);
        let (dns_tx, dns_rx) = mpsc::channel();
        let mut slots: [Option<MasterSlot>; MAX_MASTER_SERVERS] = [None, None, None, None, None];
        for (idx, &addr) in targets.iter().enumerate() {
            slots[idx] = Some(MasterSlot {
                spec: MasterTargetSpec::Socket(addr),
                resolved: Some(addr),
                generation: (idx as u64) + 1,
                last_resolve_attempt: None,
                last_resolved_at: None,
                resolving: false,
            });
        }
        Self {
            slots,
            targets,
            dedicated: 2,
            last_heartbeat: None,
            heartbeat_game: DEFAULT_MASTER_HEARTBEAT.to_owned(),
            dns_tx,
            dns_rx,
            next_generation: (MAX_MASTER_SERVERS as u64) + 1,
        }
    }

    /// Create a [`MasterManager`] from the 5 canonical `sv_master1..5` slots and `dedicated`
    /// setting. IP literals resolve immediately; hostnames are resolved asynchronously without
    /// blocking startup.
    #[must_use]
    pub fn from_slots(slot_specs: &[Option<String>; MAX_MASTER_SERVERS], dedicated: u8) -> Self {
        let mut mgr = Self::new(Vec::new());
        mgr.dedicated = dedicated;
        for (idx, raw) in slot_specs.iter().enumerate() {
            if let Some(text) = raw.as_deref() {
                let _ = mgr.set_slot(idx + 1, Some(text));
            }
        }
        mgr
    }

    /// Current `dedicated` cvar mode (`2` = internet master heartbeats enabled).
    #[must_use]
    pub const fn dedicated(&self) -> u8 {
        self.dedicated
    }

    /// Update the `dedicated` cvar mode (`2` enables master heartbeats; `0`/`1` suppress them).
    pub fn set_dedicated(&mut self, dedicated: u8) {
        self.dedicated = dedicated;
    }

    /// Replace or clear a single `sv_master1..5` slot (1-based index).
    ///
    /// Passing `None` or an empty/whitespace string clears the slot. IP literals take effect
    /// immediately; hostnames kick off an asynchronous DNS lookup on a background thread.
    pub fn set_slot(&mut self, slot_1_based: usize, raw: Option<&str>) -> bool {
        if !(1..=MAX_MASTER_SERVERS).contains(&slot_1_based) {
            return false;
        }
        let idx = slot_1_based - 1;
        let Some(spec) = raw.and_then(parse_master_target_spec) else {
            self.slots[idx] = None;
            self.rebuild_targets();
            return true;
        };

        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1).max(1);
        match spec {
            MasterTargetSpec::Socket(addr) => {
                self.slots[idx] = Some(MasterSlot {
                    spec: MasterTargetSpec::Socket(addr),
                    resolved: Some(addr),
                    generation,
                    last_resolve_attempt: None,
                    last_resolved_at: None,
                    resolving: false,
                });
                self.rebuild_targets();
            }
            MasterTargetSpec::HostPort(host_port) => {
                let mut slot = MasterSlot {
                    spec: MasterTargetSpec::HostPort(host_port.clone()),
                    resolved: None,
                    generation,
                    last_resolve_attempt: Some(Instant::now()),
                    last_resolved_at: None,
                    resolving: false,
                };
                if self.dedicated == 2 {
                    slot.resolving = true;
                    spawn_dns_resolve(idx, generation, host_port, self.dns_tx.clone());
                }
                self.slots[idx] = Some(slot);
                self.rebuild_targets();
            }
        }
        true
    }

    /// Resolved master server socket addresses currently cached across all 5 slots.
    #[must_use]
    pub fn targets(&self) -> &[SocketAddr] {
        &self.targets
    }

    /// Force the next [`Self::poll_due`] call to send an immediate heartbeat (e.g. on map load).
    pub fn request_immediate_heartbeat(&mut self) {
        self.last_heartbeat = None;
    }

    /// Drain completed background DNS lookups, schedule retries/refreshes, and return due
    /// `(target, packet)` pairs to transmit at `now`.
    ///
    /// Returns an empty list whenever `self.dedicated != 2` (e.g. LAN `dedicated 1`).
    pub fn poll_due(&mut self, now: Instant) -> Vec<(SocketAddr, Vec<u8>)> {
        let newly_resolved = self.drain_dns_results(now);
        if self.dedicated != 2 {
            return Vec::new();
        }
        self.schedule_dns_work(now);

        if self.targets.is_empty() {
            return Vec::new();
        }
        let due = self
            .last_heartbeat
            .is_none_or(|prev| now.saturating_duration_since(prev) >= MASTER_HEARTBEAT_INTERVAL);
        if due {
            self.last_heartbeat = Some(now);
            let pkt = build_master_heartbeat(&self.heartbeat_game);
            return self
                .targets
                .iter()
                .map(|&addr| (addr, pkt.clone()))
                .collect();
        }
        if !newly_resolved.is_empty() {
            let pkt = build_master_heartbeat(&self.heartbeat_game);
            return newly_resolved
                .into_iter()
                .map(|addr| (addr, pkt.clone()))
                .collect();
        }
        Vec::new()
    }

    /// Build `heartbeat flatline\n` packets for every resolved master on clean server shutdown
    /// (gated on `dedicated == 2`).
    #[must_use]
    pub fn build_shutdown_packets(&self) -> Vec<(SocketAddr, Vec<u8>)> {
        if self.dedicated != 2 || self.targets.is_empty() {
            return Vec::new();
        }
        let pkt = build_master_heartbeat(FLATLINE_HEARTBEAT);
        self.targets
            .iter()
            .map(|&addr| (addr, pkt.clone()))
            .collect()
    }

    fn drain_dns_results(&mut self, now: Instant) -> Vec<SocketAddr> {
        let mut newly_resolved = Vec::new();
        let mut changed = false;
        while let Ok(res) = self.dns_rx.try_recv() {
            let Some(slot) = self.slots.get_mut(res.slot_idx).and_then(Option::as_mut) else {
                continue;
            };
            if slot.generation != res.generation {
                continue;
            }
            slot.resolving = false;
            match res.result {
                Ok(addr) => {
                    let was_unresolved = slot.resolved.is_none();
                    if slot.resolved != Some(addr) {
                        slot.resolved = Some(addr);
                        changed = true;
                    }
                    slot.last_resolved_at = Some(now);
                    if was_unresolved {
                        newly_resolved.push(addr);
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        host = %res.host_port,
                        %err,
                        "async master server DNS resolution failed; will retry"
                    );
                }
            }
        }
        if changed {
            self.rebuild_targets();
        }
        newly_resolved
    }

    fn schedule_dns_work(&mut self, now: Instant) {
        for (idx, maybe_slot) in self.slots.iter_mut().enumerate() {
            let Some(slot) = maybe_slot.as_mut() else {
                continue;
            };
            if slot.resolving {
                continue;
            }
            let MasterTargetSpec::HostPort(ref host_port) = slot.spec else {
                continue;
            };
            let should_lookup = if slot.resolved.is_none() {
                slot.last_resolve_attempt
                    .is_none_or(|t| now.saturating_duration_since(t) >= MASTER_DNS_RETRY_INTERVAL)
            } else {
                slot.last_resolved_at
                    .is_none_or(|t| now.saturating_duration_since(t) >= MASTER_DNS_REFRESH_INTERVAL)
            };
            if should_lookup {
                slot.resolving = true;
                slot.last_resolve_attempt = Some(now);
                spawn_dns_resolve(idx, slot.generation, host_port.clone(), self.dns_tx.clone());
            }
        }
    }

    fn rebuild_targets(&mut self) {
        self.targets.clear();
        for slot in self.slots.iter().flatten() {
            if let Some(addr) = slot.resolved
                && !self.targets.contains(&addr)
            {
                self.targets.push(addr);
            }
        }
    }
}

fn spawn_dns_resolve(
    slot_idx: usize,
    generation: u64,
    host_port: String,
    tx: Sender<DnsResolveResult>,
) {
    let builder = thread::Builder::new().name(format!("etgold-master-dns-{}", slot_idx + 1));
    let _ = builder.spawn(move || {
        let result = match host_port.to_socket_addrs() {
            Ok(mut addrs) => addrs
                .next()
                .ok_or_else(|| "DNS lookup returned no addresses".to_owned()),
            Err(err) => Err(err.to_string()),
        };
        let _ = tx.send(DnsResolveResult {
            slot_idx,
            generation,
            host_port,
            result,
        });
    });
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

#[derive(Debug, Clone, Copy)]
struct RconIpState {
    last_attempt: Instant,
    consecutive_failures: u32,
    next_allowed_at: Instant,
}

/// Constant-time password validator, per-IP rate limiter, and exponential failure backoff for OOB
/// `rcon` packets.
#[derive(Debug, Default)]
pub struct RconGuard {
    entries: HashMap<IpAddr, RconIpState>,
}

impl RconGuard {
    /// Create a new [`RconGuard`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Validate an incoming RCON request from `ip`.
    ///
    /// Enforces a minimum interval ([`RCON_MIN_INTERVAL`]) plus exponential backoff on repeated
    /// bad passwords (capped at [`RCON_MAX_BACKOFF`]). When the table reaches capacity, stale
    /// entries are pruned and an entry whose penalty has expired is evicted; if every tracked IP
    /// still has an active penalty, the new unknown IP is rate-limited instead of evicting an
    /// active attacker.
    pub fn check(
        &mut self,
        ip: IpAddr,
        configured_password: &str,
        provided_password: &str,
        now: Instant,
    ) -> RconVerdict {
        if let Some(state) = self.entries.get(&ip)
            && now < state.next_allowed_at
        {
            return RconVerdict::RateLimited;
        }
        if self.entries.len() >= MAX_RCON_TRACKED_IPS && !self.entries.contains_key(&ip) {
            self.entries.retain(|_, st| {
                now < st.next_allowed_at
                    || now.saturating_duration_since(st.last_attempt) < RCON_MAX_BACKOFF
            });
            if self.entries.len() >= MAX_RCON_TRACKED_IPS {
                if let Some(evict_ip) = self
                    .entries
                    .iter()
                    .filter(|(_, st)| st.consecutive_failures == 0 && now >= st.next_allowed_at)
                    .min_by_key(|(_, st)| st.last_attempt)
                    .map(|(&addr, _)| addr)
                {
                    self.entries.remove(&evict_ip);
                } else {
                    return RconVerdict::RateLimited;
                }
            }
        }

        if configured_password.is_empty() {
            self.entries.insert(
                ip,
                RconIpState {
                    last_attempt: now,
                    consecutive_failures: 0,
                    next_allowed_at: now + RCON_MIN_INTERVAL,
                },
            );
            return RconVerdict::Denied("No rconpassword set on the server.\n");
        }

        if constant_time_eq(configured_password.as_bytes(), provided_password.as_bytes()) {
            self.entries.insert(
                ip,
                RconIpState {
                    last_attempt: now,
                    consecutive_failures: 0,
                    next_allowed_at: now + RCON_MIN_INTERVAL,
                },
            );
            RconVerdict::Allowed
        } else {
            let prev_failures = self.entries.get(&ip).map_or(0, |s| s.consecutive_failures);
            let failures = prev_failures.saturating_add(1);
            let shift = failures.saturating_sub(1).min(7);
            let backoff = RCON_MIN_INTERVAL
                .saturating_mul(1u32 << shift)
                .min(RCON_MAX_BACKOFF);
            self.entries.insert(
                ip,
                RconIpState {
                    last_attempt: now,
                    consecutive_failures: failures,
                    next_allowed_at: now + backoff,
                },
            );
            RconVerdict::Denied("Bad rconpassword.\n")
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct OobQueryBucket {
    window_start: Instant,
    last_seen: Instant,
    count: u32,
}

/// Bounded per-IP and global rate limiter for connectionless `getinfo` / `getstatus` browser
/// queries and unauthenticated pre-challenge OOB replies to mitigate UDP reflection/amplification
/// DoS.
#[derive(Debug)]
pub struct OobQueryLimiter {
    buckets: HashMap<IpAddr, OobQueryBucket>,
    window: Duration,
    max_per_window: u32,
    max_tracked_ips: usize,
    global_capacity: f64,
    global_refill_per_sec: f64,
    global_tokens: f64,
    global_last_refill: Option<Instant>,
}

impl Default for OobQueryLimiter {
    fn default() -> Self {
        Self::new(
            OOB_QUERY_WINDOW,
            OOB_QUERY_MAX_PER_WINDOW,
            MAX_OOB_QUERY_TRACKED_IPS,
        )
    }
}

impl OobQueryLimiter {
    /// Create a new [`OobQueryLimiter`] with explicit window, per-window limit, and IP cap.
    #[must_use]
    pub fn new(window: Duration, max_per_window: u32, max_tracked_ips: usize) -> Self {
        Self {
            buckets: HashMap::new(),
            window,
            max_per_window,
            max_tracked_ips: max_tracked_ips.max(1),
            global_capacity: MAX_GLOBAL_OOB_QUERIES_PER_SEC,
            global_refill_per_sec: MAX_GLOBAL_OOB_QUERIES_PER_SEC,
            global_tokens: MAX_GLOBAL_OOB_QUERIES_PER_SEC,
            global_last_refill: None,
        }
    }

    fn refill_global_tokens(&mut self, now: Instant) {
        match self.global_last_refill {
            Some(prev) if now > prev => {
                let elapsed = now.saturating_duration_since(prev).as_secs_f64();
                self.global_tokens = (self.global_tokens + elapsed * self.global_refill_per_sec)
                    .min(self.global_capacity);
                self.global_last_refill = Some(now);
            }
            Some(_) => {}
            None => {
                self.global_last_refill = Some(now);
            }
        }
    }

    /// Returns `true` if `ip` is permitted to receive a `getinfo` / `getstatus` reply at `now`.
    pub fn allow(&mut self, ip: IpAddr, now: Instant) -> bool {
        if self.max_per_window == 0 || self.global_capacity < 1.0 {
            return false;
        }
        self.refill_global_tokens(now);
        if self.global_tokens < 1.0 {
            return false;
        }
        if let Some(bucket) = self.buckets.get_mut(&ip) {
            if now.saturating_duration_since(bucket.window_start) >= self.window {
                bucket.window_start = now;
                bucket.last_seen = now;
                bucket.count = 1;
                self.global_tokens -= 1.0;
                return true;
            }
            bucket.last_seen = now;
            if bucket.count >= self.max_per_window {
                return false;
            }
            bucket.count += 1;
            self.global_tokens -= 1.0;
            return true;
        }

        if self.buckets.len() >= self.max_tracked_ips {
            self.buckets
                .retain(|_, b| now.saturating_duration_since(b.window_start) < self.window);
            if self.buckets.len() >= self.max_tracked_ips
                && let Some(oldest_ip) = self
                    .buckets
                    .iter()
                    .min_by_key(|(_, b)| b.last_seen)
                    .map(|(&addr, _)| addr)
            {
                self.buckets.remove(&oldest_ip);
            }
        }

        self.buckets.insert(
            ip,
            OobQueryBucket {
                window_start: now,
                last_seen: now,
                count: 1,
            },
        );
        self.global_tokens -= 1.0;
        true
    }

    /// Number of IPs currently tracked in the rate-limit table.
    #[must_use]
    pub fn len(&self) -> usize {
        self.buckets.len()
    }

    /// Returns `true` if no IPs are currently tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buckets.is_empty()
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
    fn master_heartbeats_are_gated_on_dedicated_2() {
        let m1 = SocketAddr::from(([127, 0, 0, 1], 27950));
        let mut mgr = MasterManager::new(vec![m1]);
        mgr.set_dedicated(1); // LAN dedicated server must never heartbeat masters.
        let t0 = Instant::now();

        assert!(mgr.poll_due(t0).is_empty());
        assert!(mgr.build_shutdown_packets().is_empty());

        mgr.set_dedicated(2);
        assert_eq!(mgr.poll_due(t0).len(), 1);
        assert_eq!(mgr.build_shutdown_packets().len(), 1);
    }

    #[test]
    fn master_target_parser_handles_bare_ipv6_and_slots() {
        assert_eq!(
            parse_master_target_spec("2001:db8::1"),
            Some(MasterTargetSpec::Socket(
                "[2001:db8::1]:27950".parse().unwrap()
            ))
        );
        assert_eq!(
            parse_master_target_spec("[2001:db8::1]:27955"),
            Some(MasterTargetSpec::Socket(
                "[2001:db8::1]:27955".parse().unwrap()
            ))
        );
        assert_eq!(
            parse_master_target_spec("[2001:db8::1]"),
            Some(MasterTargetSpec::Socket(
                "[2001:db8::1]:27950".parse().unwrap()
            ))
        );
        assert_eq!(
            parse_master_target_spec("127.0.0.1"),
            Some(MasterTargetSpec::Socket("127.0.0.1:27950".parse().unwrap()))
        );
        assert_eq!(
            parse_master_target_spec("master.etlegacy.com"),
            Some(MasterTargetSpec::HostPort(
                "master.etlegacy.com:27950".to_owned()
            ))
        );
        assert_eq!(
            parse_master_target_spec("master.etlegacy.com:27951"),
            Some(MasterTargetSpec::HostPort(
                "master.etlegacy.com:27951".to_owned()
            ))
        );
        assert_eq!(parse_master_target_spec("   "), None);

        let mut mgr = MasterManager::default();
        assert!(mgr.set_slot(1, Some("2001:db8::1")));
        assert_eq!(
            mgr.targets(),
            &["[2001:db8::1]:27950".parse::<SocketAddr>().unwrap()]
        );
        assert!(mgr.set_slot(1, Some("")));
        assert!(mgr.targets().is_empty());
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

    #[test]
    fn rcon_guard_evicts_oldest_without_wiping_active_backoff() {
        let mut guard = RconGuard::new();
        let t0 = Instant::now();
        let attacker = IpAddr::from([198, 51, 100, 1]);

        // Two bad passwords -> 2x RCON_MIN_INTERVAL backoff (1s).
        assert_eq!(
            guard.check(attacker, "secret", "bad1", t0),
            RconVerdict::Denied("Bad rconpassword.\n")
        );
        let t1 = t0 + RCON_MIN_INTERVAL;
        assert_eq!(
            guard.check(attacker, "secret", "bad2", t1),
            RconVerdict::Denied("Bad rconpassword.\n")
        );
        // Backoff is now 2 * RCON_MIN_INTERVAL; attempt after 1 * RCON_MIN_INTERVAL is blocked.
        assert_eq!(
            guard.check(attacker, "secret", "bad3", t1 + RCON_MIN_INTERVAL),
            RconVerdict::RateLimited
        );

        // Flood with > MAX_RCON_TRACKED_IPS spoofed IPs at t0..t1 (older/concurrent) — attacker's
        // fresh entry at t1 must NOT be wiped by a full-map clear().
        for i in 0..(MAX_RCON_TRACKED_IPS + 32) {
            let spoof = IpAddr::from([
                10,
                ((i >> 16) & 0xFF) as u8,
                ((i >> 8) & 0xFF) as u8,
                (i & 0xFF) as u8,
            ]);
            let _ = guard.check(spoof, "secret", "bad", t0 + Duration::from_millis(1));
        }
        assert_eq!(
            guard.check(attacker, "secret", "secret", t1 + RCON_MIN_INTERVAL),
            RconVerdict::RateLimited
        );
    }

    #[test]
    fn oob_query_limiter_throttles_per_ip_and_evicts_oldest() {
        let mut limiter = OobQueryLimiter::new(Duration::from_secs(1), 2, 4);
        let t0 = Instant::now();
        let ip1 = IpAddr::from([192, 0, 2, 1]);

        assert!(limiter.allow(ip1, t0));
        assert!(limiter.allow(ip1, t0 + Duration::from_millis(100)));
        assert!(!limiter.allow(ip1, t0 + Duration::from_millis(200)));

        // Window expires -> allowed again.
        assert!(limiter.allow(ip1, t0 + Duration::from_secs(1)));

        // Cap at 4 tracked IPs evicts only the oldest entry.
        let t1 = t0 + Duration::from_secs(2);
        for host in 10..=15u8 {
            let ip = IpAddr::from([192, 0, 2, host]);
            assert!(limiter.allow(ip, t1 + Duration::from_millis(u64::from(host))));
        }
        assert!(limiter.len() <= 4);
    }

    #[test]
    fn oob_query_limiter_enforces_global_cap_across_spoofed_ips() {
        let mut limiter = OobQueryLimiter::default();
        let t0 = Instant::now();
        let cap = MAX_GLOBAL_OOB_QUERIES_PER_SEC as usize;

        for i in 0..cap {
            let ip = IpAddr::from([10, 0, ((i >> 8) & 0xFF) as u8, (i & 0xFF) as u8]);
            assert!(limiter.allow(ip, t0));
        }
        let extra = IpAddr::from([10, 1, 0, 1]);
        assert!(!limiter.allow(extra, t0));

        // Once tokens refill over time, subsequent queries are permitted again.
        assert!(limiter.allow(extra, t0 + Duration::from_millis(50)));
    }

    #[test]
    fn rcon_guard_rejects_unknown_ip_when_table_full_of_active_penalties() {
        let mut guard = RconGuard::new();
        let t0 = Instant::now();

        for i in 0..MAX_RCON_TRACKED_IPS {
            let ip = IpAddr::from([10, 2, ((i >> 8) & 0xFF) as u8, (i & 0xFF) as u8]);
            assert_eq!(
                guard.check(ip, "secret", "bad", t0),
                RconVerdict::Denied("Bad rconpassword.\n")
            );
        }

        // Every tracked IP has an active penalty: a new unknown IP is rate-limited instead of
        // evicting an active penalized entry.
        let newcomer = IpAddr::from([198, 51, 100, 99]);
        assert_eq!(
            guard.check(newcomer, "secret", "secret", t0 + Duration::from_millis(10)),
            RconVerdict::RateLimited
        );

        // Failed entries retain their backoff history for RCON_MAX_BACKOFF and cannot be evicted
        // merely because their short next_allowed_at window elapsed.
        assert_eq!(
            guard.check(newcomer, "secret", "secret", t0 + RCON_MIN_INTERVAL),
            RconVerdict::RateLimited
        );

        // Once RCON_MAX_BACKOFF elapses, expired entries are pruned and a new IP is accepted.
        assert_eq!(
            guard.check(newcomer, "secret", "secret", t0 + RCON_MAX_BACKOFF),
            RconVerdict::Allowed
        );
    }
}
