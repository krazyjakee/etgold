//! Passive network, handshake, hardware clock-skew, and input-signature signals.

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use etgold_cvar::InfoString;
use etgold_vfs::sha256_hex;
use serde::{Deserialize, Serialize};

/// Minimum clock-skew long-window slope samples required before clock skew receives matching
/// weight.
pub const MIN_CLOCK_SKEW_SAMPLES: usize = 12;
/// Minimum non-zero angular deltas required before input signature receives matching weight.
pub const MIN_INPUT_SIGNATURE_SAMPLES: usize = 32;
/// Minimum wall-clock observation span (30 s in microseconds) between anchor bins.
pub const CLOCK_SKEW_MIN_WINDOW_US: i64 = 30_000_000;
/// Maximum wall-clock observation span (120 s in microseconds) between anchor bins.
pub const CLOCK_SKEW_MAX_WINDOW_US: i64 = 120_000_000;
/// Lower-hull aggregation bin duration (5 s in microseconds) filtering one-sided UDP jitter.
pub const CLOCK_SKEW_BIN_US: i64 = 5_000_000;
const FINGERPRINT_EVAL_STAGGER_STEP_MS: u64 = 250;
/// Per-slot connect stagger applied to periodic fingerprint evaluations so mass connects at map
/// start do not synchronize into a thundering-herd spike.
pub const FINGERPRINT_EVAL_STAGGER_STEP: Duration =
    Duration::from_millis(FINGERPRINT_EVAL_STAGGER_STEP_MS);
/// Maximum number of client fingerprint evaluations run per server tick during periodic
/// maintenance.
pub const MAX_FINGERPRINT_EVALS_PER_TICK: usize = 2;

const MAX_PLAUSIBLE_DRIFT_PPM: f64 = 2_500.0;
const MIN_STEP_JUMP_THRESHOLD_US: i64 = 25_000;
const MAX_RETAINED_SKEW_BINS: usize = 64;
const MAX_PPM_SAMPLES: usize = 512;

/// Compute the initial fingerprint evaluation stagger offset for `slot_idx` (`slot_idx * 250 ms`).
#[must_use]
pub const fn staggered_fingerprint_eval_delay(slot_idx: usize) -> Duration {
    Duration::from_millis((slot_idx as u64).saturating_mul(FINGERPRINT_EVAL_STAGGER_STEP_MS))
}

/// Network prefix extracted from a client's IP (`/24` for IPv4, `/48` for IPv6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SubnetPrefix {
    /// IPv4 `/24` prefix (first 3 octets).
    V4([u8; 3]),
    /// IPv6 `/48` prefix (first 6 bytes).
    V6([u8; 6]),
}

impl SubnetPrefix {
    /// Extract the `/24` (IPv4) or `/48` (IPv6) subnet prefix of `ip`.
    #[must_use]
    pub fn from_ip(ip: IpAddr) -> Self {
        match ip {
            IpAddr::V4(v4) => {
                let o = v4.octets();
                Self::V4([o[0], o[1], o[2]])
            }
            IpAddr::V6(v6) => {
                let o = v6.octets();
                Self::V6([o[0], o[1], o[2], o[3], o[4], o[5]])
            }
        }
    }

    /// Canonical string bucket for keyed-hash export.
    #[must_use]
    pub fn to_bucket_string(self) -> String {
        match self {
            Self::V4([a, b, c]) => format!("v4:{a}.{b}.{c}.0/24"),
            Self::V6([a, b, c, d, e, f]) => {
                format!("v6:{a:02x}{b:02x}:{c:02x}{d:02x}:{e:02x}{f:02x}::/48")
            }
        }
    }
}

/// Passive network-layer signal group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkSignal {
    pub ip: IpAddr,
    pub subnet: SubnetPrefix,
    pub asn: Option<u32>,
    pub vpn_or_hosting_asn: bool,
}

impl NetworkSignal {
    /// Construct a [`NetworkSignal`] from an observed client IP and optional ASN metadata.
    #[must_use]
    pub fn new(ip: IpAddr, asn: Option<u32>, vpn_or_hosting_asn: bool) -> Self {
        Self {
            ip,
            subnet: SubnetPrefix::from_ip(ip),
            asn,
            vpn_or_hosting_asn,
        }
    }
}

/// Passive JA3-style handshake fingerprint hash.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct HandshakeSignal {
    /// Hex SHA-256 digest of canonicalized userinfo key order, `etgold` cap bits, `etVersion`,
    /// connect-timing bucket, and packet-size bucket.
    pub ja3_hash: String,
    /// `etgold` capability string if present.
    pub etgold_key: Option<String>,
}

impl HandshakeSignal {
    /// Build a JA3-style handshake fingerprint from `connect` userinfo, connect latency (ms), and
    /// connect packet length.
    #[must_use]
    pub fn from_connect(userinfo: &InfoString, connect_rtt_ms: u32, packet_len: usize) -> Self {
        let mut canonical = String::new();
        for (k, _) in userinfo.iter() {
            canonical.push_str(k);
            canonical.push(',');
        }
        canonical.push('|');
        if let Some(etv) = userinfo.get("etVersion") {
            canonical.push_str(etv);
        }
        canonical.push('|');
        let etgold_key = userinfo.get("etgold").map(ToOwned::to_owned);
        if let Some(ref eg) = etgold_key {
            canonical.push_str(eg);
        }
        canonical.push('|');
        // Coarse buckets keep the hash stable across minor network jitter.
        let rtt_bucket = connect_rtt_ms / 25;
        let len_bucket = packet_len / 16;
        canonical.push_str(&format!("{rtt_bucket}:{len_bucket}"));

        Self {
            ja3_hash: sha256_hex(canonical.as_bytes()),
            etgold_key,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct ActiveSkewBin {
    start_server_us: i64,
    min_offset_us: i64,
    server_us_at_min: i64,
    client_us_at_min: i64,
}

#[derive(Debug, Clone, Copy)]
struct CompletedSkewBin {
    segment_id: u64,
    min_offset_us: i64,
    server_us: i64,
    client_us: i64,
}

/// Robust crystal-oscillator clock-skew estimator (ppm drift) based on wall-clock packet arrival
/// cadence over long windows (30–120 s) rather than `CL_AdjustTimeDelta`-steered
/// `usercmd.server_time`.
///
/// One-sided UDP queueing jitter is suppressed by taking the minimum `(server_us - client_us)`
/// lower-hull anchor inside each 5-second bin. Persistent offset steps (alt-tabs, stalls, or time
/// jumps) automatically start a new continuous segment so cross-step slopes are never emitted.
#[derive(Debug, Clone, Default)]
pub struct ClockSkewEstimator {
    cadence_initialized: bool,
    cadence_client_us: i64,
    active_bin: Option<ActiveSkewBin>,
    segment_id: u64,
    completed_bins: VecDeque<CompletedSkewBin>,
    ppm_samples: VecDeque<f64>,
}

impl ClockSkewEstimator {
    /// Feed a client move packet arrival using server monotonic wall-clock time
    /// (`server_arrival_us` in microseconds) and the packet's unadjusted local command duration
    /// (`cmd_elapsed_us`, e.g. sum of `usercmd.msec * 1000` for newly received commands).
    ///
    /// Because `cmd_elapsed_us` reflects local command generation cadence rather than
    /// `CL_AdjustTimeDelta`-adjusted `usercmd.server_time`, this directly tracks hardware crystal
    /// drift over 30–120 s windows.
    pub fn record_packet_arrival(&mut self, server_arrival_us: i64, cmd_elapsed_us: i64) {
        if !(1..=1_000_000).contains(&cmd_elapsed_us) {
            return;
        }
        if !self.cadence_initialized {
            self.cadence_initialized = true;
            self.cadence_client_us = 0;
            self.record_wall_clock_sample(server_arrival_us, 0);
        } else {
            self.cadence_client_us = self.cadence_client_us.saturating_add(cmd_elapsed_us);
            self.record_wall_clock_sample(server_arrival_us, self.cadence_client_us);
        }
    }

    /// Feed a raw `(server_arrival_us, client_local_us)` microsecond observation pair directly
    /// into the 5-second lower-hull bin filter and 30–120 s slope estimator.
    pub fn record_wall_clock_sample(&mut self, server_arrival_us: i64, client_local_us: i64) {
        let offset_us = server_arrival_us.saturating_sub(client_local_us);
        match self.active_bin {
            None => {
                self.active_bin = Some(ActiveSkewBin {
                    start_server_us: server_arrival_us,
                    min_offset_us: offset_us,
                    server_us_at_min: server_arrival_us,
                    client_us_at_min: client_local_us,
                });
            }
            Some(mut bin) => {
                let elapsed = server_arrival_us.saturating_sub(bin.start_server_us);
                if elapsed < 0 {
                    // Non-monotonic server timestamp: discard active bin and start a fresh segment.
                    self.segment_id = self.segment_id.wrapping_add(1);
                    self.active_bin = Some(ActiveSkewBin {
                        start_server_us: server_arrival_us,
                        min_offset_us: offset_us,
                        server_us_at_min: server_arrival_us,
                        client_us_at_min: client_local_us,
                    });
                    return;
                }
                if elapsed >= CLOCK_SKEW_BIN_US {
                    self.commit_bin(bin);
                    self.active_bin = Some(ActiveSkewBin {
                        start_server_us: server_arrival_us,
                        min_offset_us: offset_us,
                        server_us_at_min: server_arrival_us,
                        client_us_at_min: client_local_us,
                    });
                } else {
                    if offset_us < bin.min_offset_us {
                        bin.min_offset_us = offset_us;
                        bin.server_us_at_min = server_arrival_us;
                        bin.client_us_at_min = client_local_us;
                    }
                    self.active_bin = Some(bin);
                }
            }
        }
    }

    /// Compatibility helper accepting millisecond `(server_ms, client_ms)` pairs and forwarding
    /// them into the microsecond wall-clock estimator.
    pub fn record_sample(&mut self, server_ms: i64, client_ms: i64) {
        self.record_wall_clock_sample(
            server_ms.saturating_mul(1000),
            client_ms.saturating_mul(1000),
        );
    }

    fn commit_bin(&mut self, bin: ActiveSkewBin) {
        if let Some(prev) = self.completed_bins.back().copied() {
            let bin_dt_us = bin.server_us_at_min.saturating_sub(prev.server_us);
            let offset_jump_us = bin.min_offset_us.saturating_sub(prev.min_offset_us).abs();
            // Allow at most max(25 ms, 3000 ppm * bin_dt) change between consecutive bins; larger
            // shifts represent time-sync steps, lag bursts, or alt-tabs and split the segment.
            let max_allowed_jump =
                MIN_STEP_JUMP_THRESHOLD_US.max((bin_dt_us.abs().saturating_mul(3)) / 1000);
            if !(1..=CLOCK_SKEW_MAX_WINDOW_US).contains(&bin_dt_us)
                || offset_jump_us > max_allowed_jump
            {
                self.segment_id = self.segment_id.wrapping_add(1);
            }
        }

        let completed = CompletedSkewBin {
            segment_id: self.segment_id,
            min_offset_us: bin.min_offset_us,
            server_us: bin.server_us_at_min,
            client_us: bin.client_us_at_min,
        };

        for earlier in &self.completed_bins {
            if earlier.segment_id != completed.segment_id {
                continue;
            }
            let ds = completed.server_us.saturating_sub(earlier.server_us);
            if !(CLOCK_SKEW_MIN_WINDOW_US..=CLOCK_SKEW_MAX_WINDOW_US).contains(&ds) {
                continue;
            }
            let dc = completed.client_us.saturating_sub(earlier.client_us);
            let ppm = ((dc - ds) as f64 / ds as f64) * 1_000_000.0;
            if ppm.is_finite() && ppm.abs() <= MAX_PLAUSIBLE_DRIFT_PPM {
                if self.ppm_samples.len() >= MAX_PPM_SAMPLES {
                    self.ppm_samples.pop_front();
                }
                self.ppm_samples.push_back(ppm);
            }
        }

        if self.completed_bins.len() >= MAX_RETAINED_SKEW_BINS {
            self.completed_bins.pop_front();
        }
        self.completed_bins.push_back(completed);
    }

    /// Estimate the clock skew in ppm along with a confidence score (`0.0..=1.0`).
    #[must_use]
    pub fn estimate(&self) -> Option<ClockSkewSignal> {
        if self.ppm_samples.len() < MIN_CLOCK_SKEW_SAMPLES {
            return None;
        }
        let mut sorted: Vec<f64> = self.ppm_samples.iter().copied().collect();
        sorted.sort_by(f64::total_cmp);
        let mid = sorted.len() / 2;
        let median_ppm = if !sorted.len().is_multiple_of(2) {
            sorted[mid]
        } else {
            0.5 * (sorted[mid - 1] + sorted[mid])
        };
        let q1 = sorted[sorted.len() / 4];
        let q3 = sorted[(sorted.len() * 3) / 4];
        let iqr = (q3 - q1).abs();
        let confidence = (1.0 - (iqr / 80.0)).clamp(0.1, 1.0) as f32;
        Some(ClockSkewSignal {
            drift_ppm: median_ppm as f32,
            sample_count: self.ppm_samples.len() as u32,
            confidence,
        })
    }
}

/// Measured hardware clock-skew hard signal.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct ClockSkewSignal {
    /// Estimated clock drift in parts per million (ppm).
    pub drift_ppm: f32,
    /// Number of clean long-window intervals contributing to the estimate.
    pub sample_count: u32,
    /// Stability confidence in `0.0..=1.0`.
    pub confidence: f32,
}

impl ClockSkewSignal {
    /// Primary 15 ppm quantised bucket for keyed-hash export.
    #[must_use]
    pub fn quantised_bucket(&self) -> i32 {
        (self.drift_ppm / 15.0).round() as i32
    }

    /// Dual-shifted overlapping 15 ppm bucket pair `[primary, half_shifted]` so values straddling
    /// a 15 ppm boundary still share at least one bucket across servers.
    #[must_use]
    pub fn quantised_buckets(&self) -> [i32; 2] {
        let primary = self.quantised_bucket();
        let shifted = ((self.drift_ppm + 7.5) / 15.0).round() as i32;
        [primary, shifted]
    }
}

/// Passive input-signature estimator tracking smallest 16-bit angle-delta step (sensitivity ×
/// mouse resolution) and command-interval cadence, while detecting mouse smoothing / acceleration
/// so smoothed inputs automatically reduce divisor weight.
///
/// [`Self::estimate`] scans candidate divisors `2..=256` and should only be invoked periodically
/// (e.g. every 30–60 s) or on client disconnect, never per packet.
#[derive(Debug, Clone, Default)]
pub struct InputSignatureEstimator {
    nonzero_angle_deltas: Vec<u16>,
    cmd_intervals_ms: Vec<u16>,
    last_angles: Option<[i32; 2]>,
    last_cmd_time: Option<i32>,
}

impl InputSignatureEstimator {
    /// Record a client `usercmd_t` (`server_time`, `[pitch_short, yaw_short]`).
    pub fn record_usercmd(&mut self, server_time: i32, pitch_short: i32, yaw_short: i32) {
        if let Some(prev_time) = self.last_cmd_time {
            let dt = server_time.wrapping_sub(prev_time);
            if (1..=250).contains(&dt) && self.cmd_intervals_ms.len() < 1024 {
                self.cmd_intervals_ms.push(dt as u16);
            }
        }
        self.last_cmd_time = Some(server_time);

        if let Some([prev_p, prev_y]) = self.last_angles {
            let dp = (pitch_short.wrapping_sub(prev_p) as i16).unsigned_abs();
            let dy = (yaw_short.wrapping_sub(prev_y) as i16).unsigned_abs();
            for d in [dp, dy] {
                if d > 0 && d < 8192 && self.nonzero_angle_deltas.len() < 2048 {
                    self.nonzero_angle_deltas.push(d);
                }
            }
        }
        self.last_angles = Some([pitch_short, yaw_short]);
    }

    /// Estimate the player's input signature, automatically down-weighting the angle-step divisor
    /// when mouse acceleration or smoothing destroys exact grid divisibility.
    #[must_use]
    pub fn estimate(&self) -> Option<InputSignatureSignal> {
        if self.nonzero_angle_deltas.len() < MIN_INPUT_SIGNATURE_SAMPLES {
            return None;
        }
        let (best_step, best_fit) = find_angle_step_divisor(&self.nonzero_angle_deltas);

        let divisor_confidence = if best_step >= 2 {
            ((best_fit - 0.80) / 0.20).clamp(0.0, 1.0)
        } else {
            0.0
        };

        let median_interval_ms = median_cmd_interval(&self.cmd_intervals_ms);

        Some(InputSignatureSignal {
            angle_step_divisor: best_step,
            divisor_confidence,
            median_cmd_interval_ms: median_interval_ms,
        })
    }
}

pub(super) fn find_angle_step_divisor(deltas: &[u16]) -> (u16, f32) {
    let max_delta = deltas.iter().copied().max().unwrap_or(0);
    if max_delta < 2 {
        return (1, 0.0);
    }
    let total = deltas.len() as f32;
    if max_delta < 256 {
        let mut hist = [0u16; 256];
        for &d in deltas {
            hist[usize::from(d)] += 1;
        }
        scan_divisor_histogram(&hist, usize::from(max_delta), total)
    } else {
        let limit = usize::from(max_delta);
        let mut hist = vec![0u16; limit + 1];
        for &d in deltas {
            hist[usize::from(d)] += 1;
        }
        scan_divisor_histogram(&hist, limit, total)
    }
}

fn scan_divisor_histogram(hist: &[u16], max_delta: usize, total: f32) -> (u16, f32) {
    let upper = max_delta.min(256);
    for candidate in (2..=upper).rev() {
        let mut matching = 0u32;
        let mut multiple = candidate;
        while multiple <= max_delta {
            matching += u32::from(hist[multiple]);
            multiple += candidate;
        }
        let fit = matching as f32 / total;
        if fit >= 0.85 {
            return (candidate as u16, fit);
        }
    }
    (1, 0.0)
}

pub(super) fn median_cmd_interval(intervals: &[u16]) -> u16 {
    if intervals.is_empty() {
        return 8;
    }
    // `record_usercmd` bounds intervals to `1..=250`, so a stack histogram computes the exact
    // median with zero allocations.
    let mut hist = [0u16; 256];
    for &iv in intervals {
        hist[usize::from(iv.min(255))] += 1;
    }
    let target = intervals.len() / 2;
    let mut seen = 0usize;
    for (val, &count) in hist.iter().enumerate() {
        seen += usize::from(count);
        if seen > target {
            return val as u16;
        }
    }
    8
}

/// Measured input-signature hard signal.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct InputSignatureSignal {
    /// Dominant 16-bit angle-delta step (sensitivity × mouse DPI). `1` when unquantised/smoothed.
    pub angle_step_divisor: u16,
    /// Confidence (`0.0..=1.0`) that the angle step reflects raw mouse input rather than accel.
    pub divisor_confidence: f32,
    /// Median client `usercmd_t` interval in ms (reflects frame rate / `cl_maxpackets`).
    pub median_cmd_interval_ms: u16,
}

impl InputSignatureSignal {
    /// Dual-shifted 2 ms command-interval bucket pair `[interval / 2, (interval + 1) / 2]` so
    /// `±1 ms` cadence jitter always matches on at least one bucket across servers.
    #[must_use]
    pub const fn quantised_interval_buckets(&self) -> [u16; 2] {
        [
            self.median_cmd_interval_ms / 2,
            self.median_cmd_interval_ms.saturating_add(1) / 2,
        ]
    }
}

/// Weak identity hints (easily changed by a cheater, low weight only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityHints {
    pub et_guid: Option<String>,
    pub names: Vec<String>,
    pub auth_account: Option<String>,
}

/// Complete server-side player fingerprint record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlayerFingerprint {
    pub network: NetworkSignal,
    pub handshake: HandshakeSignal,
    pub clock_skew: Option<ClockSkewSignal>,
    pub input_signature: Option<InputSignatureSignal>,
    pub identity: IdentityHints,
    /// Unix epoch seconds when this record was last observed.
    pub last_seen_epoch_secs: u64,
    /// Optional ban expiration timestamp (Unix epoch seconds); `None` if not banned.
    pub ban_expires_epoch_secs: Option<u64>,
    /// Optional linked evidence clip ID.
    pub evidence_clip_id: Option<u64>,
}

/// Helper for tests and diagnostics to verify IPv4 `/24` prefix masking.
#[must_use]
pub fn ipv4_subnet(a: u8, b: u8, c: u8, d: u8) -> SubnetPrefix {
    SubnetPrefix::from_ip(IpAddr::V4(Ipv4Addr::new(a, b, c, d)))
}

/// Helper for tests and diagnostics to verify IPv6 `/48` prefix masking.
#[must_use]
pub fn ipv6_subnet(v6: Ipv6Addr) -> SubnetPrefix {
    SubnetPrefix::from_ip(IpAddr::V6(v6))
}
