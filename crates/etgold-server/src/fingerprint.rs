//! Passive server-side player fingerprinting, weighted similarity matching, privacy retention,
//! disk persistence, and RFC 2104 HMAC-SHA256 shared ban lists (plan §10.5.1–§10.5.2, #55, #82).
//!
//! No client-side probing and no login requirement: every signal is observed passively from
//! packets the server already receives.

use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use etgold_cvar::InfoString;
use etgold_vfs::sha256_hex;
use serde::{Deserialize, Serialize};

/// Default per-server fingerprint retention period (90 days, plan §10.5.2).
pub const DEFAULT_RETENTION_DAYS: u64 = 90;
/// Default maximum number of records retained in [`FingerprintStore`] before LRU eviction (#82).
pub const DEFAULT_MAX_FINGERPRINT_RECORDS: usize = 16_384;
/// Seconds per day.
pub const SECS_PER_DAY: u64 = 86_400;
/// Minimum clock-skew long-window slope samples required before clock skew receives matching
/// weight.
pub const MIN_CLOCK_SKEW_SAMPLES: usize = 12;
/// Minimum non-zero angular deltas required before input signature receives matching weight.
pub const MIN_INPUT_SIGNATURE_SAMPLES: usize = 32;
/// Minimum wall-clock observation span (30 s in microseconds) between anchor bins (#82).
pub const CLOCK_SKEW_MIN_WINDOW_US: i64 = 30_000_000;
/// Maximum wall-clock observation span (120 s in microseconds) between anchor bins (#82).
pub const CLOCK_SKEW_MAX_WINDOW_US: i64 = 120_000_000;
/// Lower-hull aggregation bin duration (5 s in microseconds) filtering one-sided UDP jitter (#82).
pub const CLOCK_SKEW_BIN_US: i64 = 5_000_000;
/// Standard disclosure text surfaced in server info / operator docs (§10.5.2).
pub const PRIVACY_DISCLOSURE_NOTICE: &str = "This server records passive connection and input \
    fingerprints (network prefix, handshake metadata, clock drift, and input step signature) for \
    anti-cheat and ban enforcement. Records are retained for up to 90 days (or until ban expiry) \
    and shared ban lists contain only keyed hashes, never raw data.";

const SHA256_BLOCK_SIZE: usize = 64;
const MAX_PLAUSIBLE_DRIFT_PPM: f64 = 2_500.0;
const MIN_STEP_JUMP_THRESHOLD_US: i64 = 25_000;
const MAX_RETAINED_SKEW_BINS: usize = 64;
const MAX_PPM_SAMPLES: usize = 512;

const STORE_MAGIC: &[u8; 4] = b"EGFP";
const STORE_VERSION: u32 = 1;
const MAX_PERSISTED_RECORDS: usize = 1_000_000;
const MAX_PERSISTED_NAMES: usize = 64;
const MAX_PERSISTED_STR_LEN: usize = 1024;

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

/// Passive network-layer signal group (§10.5.1).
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

/// Passive JA3-style handshake fingerprint hash (§10.5.1).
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
/// `usercmd.server_time` (plan §10.5.1, issue #55, #82).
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
    /// (`cmd_elapsed_us`, e.g. sum of `usercmd.msec * 1000` for newly received commands) (#82).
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
    /// into the 5-second lower-hull bin filter and 30–120 s slope estimator (#82).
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
        // Interquartile range measures stability; tight IQR -> high confidence.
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
    /// a 15 ppm boundary still share at least one bucket across servers (#82).
    #[must_use]
    pub fn quantised_buckets(&self) -> [i32; 2] {
        let primary = self.quantised_bucket();
        let shifted = ((self.drift_ppm + 7.5) / 15.0).round() as i32;
        [primary, shifted]
    }
}

/// Passive input-signature estimator tracking smallest 16-bit angle-delta step (sensitivity ×
/// mouse resolution) and command-interval cadence, while detecting mouse smoothing / acceleration
/// so smoothed inputs automatically reduce divisor weight (§10.5.1, issue #55).
///
/// Note: [`Self::estimate`] scans candidate divisors `2..=256` and should only be invoked
/// periodically (e.g. every 30–60 s) or on client disconnect, never per packet (#82).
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
        // Find the largest candidate step `g` in `2..=256` that cleanly divides >= 85% of observed
        // deltas (robust to occasional outliers while refusing to hallucinate a step on smoothed
        // or accelerated continuous mouse input).
        let total = self.nonzero_angle_deltas.len() as f32;
        let mut best_step = 1u16;
        let mut best_fit = 0.0f32;
        for candidate in (2u16..=256).rev() {
            let matching = self
                .nonzero_angle_deltas
                .iter()
                .filter(|&&d| d.is_multiple_of(candidate))
                .count() as f32;
            let fit = matching / total;
            if fit >= 0.85 {
                best_step = candidate;
                best_fit = fit;
                break;
            }
        }

        // If no step >= 2 fits >= 85% of deltas (e.g. heavy mouse acceleration or smoothing),
        // divisor confidence drops to ~0 so it never causes false matches.
        let divisor_confidence = if best_step >= 2 {
            ((best_fit - 0.80) / 0.20).clamp(0.0, 1.0)
        } else {
            0.0
        };

        let median_interval_ms = if self.cmd_intervals_ms.is_empty() {
            8
        } else {
            let mut iv = self.cmd_intervals_ms.clone();
            iv.sort_unstable();
            iv[iv.len() / 2]
        };

        Some(InputSignatureSignal {
            angle_step_divisor: best_step,
            divisor_confidence,
            median_cmd_interval_ms: median_interval_ms,
        })
    }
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
    /// `±1 ms` cadence jitter always matches on at least one bucket across servers (#82).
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

/// Complete server-side player fingerprint record (§10.5.1).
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

/// Confidence tier of a fingerprint match against a banned player (§10.5.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum MatchConfidence {
    /// Below operator review threshold — no action.
    None,
    /// Possible match — flag for admin review with breakdown.
    Possible,
    /// High-confidence match (requires at least one agreeing hard signal: clock skew or input).
    High,
}

/// Action recommended by [`FingerprintMatcher`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FingerprintAction {
    None,
    FlagForReview,
    AutoKick,
}

/// Per-signal similarity breakdown presented to server admins.
#[derive(Debug, Clone, PartialEq)]
pub struct MatchBreakdown {
    pub network_score: f32,
    pub handshake_score: f32,
    pub clock_skew_score: f32,
    pub input_signature_score: f32,
    pub identity_score: f32,
    pub total_score: f32,
    pub hard_signal_agreed: bool,
    pub confidence: MatchConfidence,
    pub action: FingerprintAction,
}

/// Weighted similarity matcher enforcing the §10.5.1 false-positive guard:
/// **network + handshake (+ weak hints) alone can NEVER reach [`MatchConfidence::High`].**
#[derive(Debug, Clone)]
pub struct FingerprintMatcher {
    pub possible_threshold: f32,
    pub high_threshold: f32,
    /// Default is `false` (flag-only, matching "detection flags; humans decide").
    pub auto_kick_high_confidence: bool,
}

impl Default for FingerprintMatcher {
    fn default() -> Self {
        Self {
            possible_threshold: 0.40,
            high_threshold: 0.65,
            auto_kick_high_confidence: false,
        }
    }
}

impl FingerprintMatcher {
    /// Compare an incoming player's `candidate` fingerprint against a `banned` fingerprint.
    #[must_use]
    pub fn compare(
        &self,
        candidate: &PlayerFingerprint,
        banned: &PlayerFingerprint,
    ) -> MatchBreakdown {
        // 1. Network signal (max weight 0.18).
        let network_score = if candidate.network.ip == banned.network.ip {
            0.18
        } else if candidate.network.subnet == banned.network.subnet {
            0.12
        } else if candidate.network.asn.is_some() && candidate.network.asn == banned.network.asn {
            0.06
        } else {
            0.0
        };

        // 2. Handshake JA3 hash (max weight 0.15).
        let handshake_score = if candidate.handshake.ja3_hash == banned.handshake.ja3_hash {
            0.15
        } else {
            0.0
        };

        // 3. Clock skew hard signal (max weight 0.35).
        let (clock_skew_score, clock_agreed) = match (candidate.clock_skew, banned.clock_skew) {
            (Some(a), Some(b)) => {
                let diff = (a.drift_ppm - b.drift_ppm).abs();
                let conf = a.confidence.min(b.confidence);
                if diff <= 20.0 && conf >= 0.4 {
                    (0.35 * conf * (1.0 - diff / 40.0), true)
                } else {
                    (0.0, false)
                }
            }
            _ => (0.0, false),
        };

        // 4. Input signature hard signal (max weight 0.35).
        let (input_signature_score, input_agreed) =
            match (candidate.input_signature, banned.input_signature) {
                (Some(a), Some(b)) => {
                    let step_match = a.angle_step_divisor >= 2
                        && a.angle_step_divisor == b.angle_step_divisor
                        && a.divisor_confidence.min(b.divisor_confidence) >= 0.5;
                    let interval_match =
                        a.median_cmd_interval_ms.abs_diff(b.median_cmd_interval_ms) <= 1;
                    if step_match {
                        let conf = a.divisor_confidence.min(b.divisor_confidence);
                        let bonus = if interval_match { 0.05 } else { 0.0 };
                        ((0.30 * conf + bonus).min(0.35), true)
                    } else {
                        (0.0, false)
                    }
                }
                _ => (0.0, false),
            };

        // 5. Weak identity hints (max weight 0.12).
        let mut identity_score = 0.0f32;
        if candidate.identity.et_guid.is_some()
            && candidate.identity.et_guid == banned.identity.et_guid
        {
            identity_score += 0.08;
        }
        if candidate.identity.auth_account.is_some()
            && candidate.identity.auth_account == banned.identity.auth_account
        {
            identity_score += 0.12;
        }
        identity_score = identity_score.min(0.12);

        let total_score = (network_score
            + handshake_score
            + clock_skew_score
            + input_signature_score
            + identity_score)
            .min(1.0);
        let hard_signal_agreed = clock_agreed || input_agreed;

        let confidence = if total_score >= self.high_threshold && hard_signal_agreed {
            MatchConfidence::High
        } else if total_score >= self.possible_threshold {
            MatchConfidence::Possible
        } else {
            MatchConfidence::None
        };

        let action = match confidence {
            MatchConfidence::None => FingerprintAction::None,
            MatchConfidence::Possible => FingerprintAction::FlagForReview,
            MatchConfidence::High => {
                if self.auto_kick_high_confidence {
                    FingerprintAction::AutoKick
                } else {
                    FingerprintAction::FlagForReview
                }
            }
        };

        MatchBreakdown {
            network_score,
            handshake_score,
            clock_skew_score,
            input_signature_score,
            identity_score,
            total_score,
            hard_signal_agreed,
            confidence,
            action,
        }
    }
}

/// Keyed-hash shared ban entry (§10.5.2, #82): contains ONLY RFC 2104 HMAC-SHA256 digests of
/// dual-shifted quantised signal buckets and optional evidence clip metadata — raw IPs, GUIDs,
/// and raw signals NEVER leave the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedBanEntry {
    pub subnet_hash: String,
    pub handshake_hash: String,
    /// Dual-shifted `[primary, half_shifted]` HMAC-SHA256 hashes of quantised clock-skew buckets
    /// so values near a 15 ppm boundary match reliably across servers (#82).
    pub clock_skew_hashes: Option<[String; 2]>,
    /// Dual-shifted `[primary, half_shifted]` HMAC-SHA256 hashes of
    /// `(angle_step_divisor, cmd_interval_bucket)` so `±1 ms` jitter matches reliably (#82).
    pub input_step_hashes: Option<[String; 2]>,
    pub evidence_clip_id: Option<u64>,
    pub reason: String,
    pub expires_epoch_secs: u64,
}

impl SharedBanEntry {
    /// Export `fp` into a privacy-preserving [`SharedBanEntry`] keyed with `shared_secret` using
    /// standard RFC 2104 HMAC-SHA256 and dual-shifted overlapping buckets (#82).
    #[must_use]
    pub fn from_fingerprint(
        fp: &PlayerFingerprint,
        shared_secret: &[u8],
        reason: impl Into<String>,
        expires_epoch_secs: u64,
    ) -> Self {
        let subnet_hash = keyed_bucket_hash(
            shared_secret,
            "subnet",
            &fp.network.subnet.to_bucket_string(),
        );
        let handshake_hash = keyed_bucket_hash(shared_secret, "handshake", &fp.handshake.ja3_hash);
        let clock_skew_hashes = fp.clock_skew.filter(|c| c.confidence >= 0.4).map(|c| {
            let [b0, b1] = c.quantised_buckets();
            [
                keyed_bucket_hash(shared_secret, "clock_ppm_a", &b0.to_string()),
                keyed_bucket_hash(shared_secret, "clock_ppm_b", &b1.to_string()),
            ]
        });
        let input_step_hashes = fp
            .input_signature
            .filter(|i| i.angle_step_divisor >= 2 && i.divisor_confidence >= 0.5)
            .map(|i| {
                let [ib0, ib1] = i.quantised_interval_buckets();
                [
                    keyed_bucket_hash(
                        shared_secret,
                        "input_step_a",
                        &format!("{}:{ib0}", i.angle_step_divisor),
                    ),
                    keyed_bucket_hash(
                        shared_secret,
                        "input_step_b",
                        &format!("{}:{ib1}", i.angle_step_divisor),
                    ),
                ]
            });

        Self {
            subnet_hash,
            handshake_hash,
            clock_skew_hashes,
            input_step_hashes,
            evidence_clip_id: fp.evidence_clip_id,
            reason: reason.into(),
            expires_epoch_secs,
        }
    }

    /// Match a local `candidate` fingerprint against this imported shared ban entry using
    /// `shared_secret`, enforcing the same hard-signal requirement for [`MatchConfidence::High`].
    #[must_use]
    pub fn match_candidate(
        &self,
        candidate: &PlayerFingerprint,
        shared_secret: &[u8],
    ) -> MatchConfidence {
        let cand = Self::from_fingerprint(candidate, shared_secret, "", 0);
        let mut hard_matches = 0u32;
        if let (Some(a), Some(b)) = (&cand.clock_skew_hashes, &self.clock_skew_hashes)
            && (a[0] == b[0] || a[1] == b[1])
        {
            hard_matches += 1;
        }
        if let (Some(a), Some(b)) = (&cand.input_step_hashes, &self.input_step_hashes)
            && (a[0] == b[0] || a[1] == b[1])
        {
            hard_matches += 1;
        }
        let soft_matches = u32::from(cand.subnet_hash == self.subnet_hash)
            + u32::from(cand.handshake_hash == self.handshake_hash);

        if hard_matches >= 2 || (hard_matches >= 1 && soft_matches >= 1) {
            MatchConfidence::High
        } else if hard_matches >= 1 || soft_matches >= 2 {
            MatchConfidence::Possible
        } else {
            MatchConfidence::None
        }
    }
}

#[derive(Debug, Clone)]
struct StoredFingerprint {
    fp: PlayerFingerprint,
    last_touch: u64,
}

/// Per-server fingerprint store enforcing a bounded LRU / oldest-seen capacity cap, configurable
/// retention policy (default 90 days, keeping banned records until ban expiry per §10.5.2), and
/// atomic disk persistence under `fs_homepath` (#82).
#[derive(Debug)]
pub struct FingerprintStore {
    retention_secs: u64,
    max_records: usize,
    access_counter: u64,
    records: HashMap<String, StoredFingerprint>,
}

impl Default for FingerprintStore {
    fn default() -> Self {
        Self::new(DEFAULT_RETENTION_DAYS)
    }
}

impl FingerprintStore {
    /// Create a new [`FingerprintStore`] with the given retention window in days and default
    /// [`DEFAULT_MAX_FINGERPRINT_RECORDS`] LRU capacity cap.
    #[must_use]
    pub fn new(retention_days: u64) -> Self {
        Self::with_capacity(retention_days, DEFAULT_MAX_FINGERPRINT_RECORDS)
    }

    /// Create a new [`FingerprintStore`] with explicit retention window (days) and hard maximum
    /// record count (#82).
    #[must_use]
    pub fn with_capacity(retention_days: u64, max_records: usize) -> Self {
        Self {
            retention_secs: retention_days.max(1).saturating_mul(SECS_PER_DAY),
            max_records: max_records.max(1),
            access_counter: 0,
            records: HashMap::new(),
        }
    }

    /// Default persistence file path under `fs_homepath` (outside mod directories so VFS never
    /// mounts it).
    #[must_use]
    pub fn default_store_path(home_path: &Path) -> PathBuf {
        home_path.join("etgold-fingerprints.dat")
    }

    /// Configured maximum record capacity.
    #[must_use]
    pub const fn max_records(&self) -> usize {
        self.max_records
    }

    /// Insert or update a player fingerprint record under a server-local record ID.
    ///
    /// When at `max_records`, evicts the oldest-seen / least-recently-used **non-banned** record
    /// first so a connect flood can never push active bans out of memory; falls back to the oldest
    /// banned record only if every slot holds a ban (#82).
    pub fn upsert(&mut self, record_id: impl Into<String>, fp: PlayerFingerprint) {
        let key = record_id.into();
        self.access_counter = self.access_counter.wrapping_add(1);
        let touch = self.access_counter;

        if let Some(existing) = self.records.get_mut(&key) {
            existing.fp = fp;
            existing.last_touch = touch;
            return;
        }

        while self.records.len() >= self.max_records {
            if !self.evict_one_lru() {
                break;
            }
        }

        self.records.insert(
            key,
            StoredFingerprint {
                fp,
                last_touch: touch,
            },
        );
    }

    fn evict_one_lru(&mut self) -> bool {
        // Prefer evicting the oldest-seen / least-recently-used unbanned record.
        let unbanned_victim = self
            .records
            .iter()
            .filter(|(_, entry)| entry.fp.ban_expires_epoch_secs.is_none())
            .min_by_key(|(_, entry)| (entry.fp.last_seen_epoch_secs, entry.last_touch))
            .map(|(k, _)| k.clone());

        let victim = unbanned_victim.or_else(|| {
            self.records
                .iter()
                .min_by_key(|(_, entry)| (entry.fp.last_seen_epoch_secs, entry.last_touch))
                .map(|(k, _)| k.clone())
        });

        if let Some(key) = victim {
            self.records.remove(&key);
            true
        } else {
            false
        }
    }

    /// Look up a stored fingerprint by record ID.
    #[must_use]
    pub fn get(&self, record_id: &str) -> Option<&PlayerFingerprint> {
        self.records.get(record_id).map(|entry| &entry.fp)
    }

    /// Mutably look up a stored fingerprint and refresh its LRU recency.
    pub fn get_mut(&mut self, record_id: &str) -> Option<&mut PlayerFingerprint> {
        self.access_counter = self.access_counter.wrapping_add(1);
        let touch = self.access_counter;
        let entry = self.records.get_mut(record_id)?;
        entry.last_touch = touch;
        Some(&mut entry.fp)
    }

    /// Mark an existing record as banned (or clear its ban with `None`) and optionally link an
    /// evidence clip ID. Returns `true` if `record_id` existed.
    pub fn set_ban(
        &mut self,
        record_id: &str,
        expires_epoch_secs: Option<u64>,
        evidence_clip_id: Option<u64>,
    ) -> bool {
        let Some(fp) = self.get_mut(record_id) else {
            return false;
        };
        fp.ban_expires_epoch_secs = expires_epoch_secs;
        if evidence_clip_id.is_some() {
            fp.evidence_clip_id = evidence_clip_id;
        }
        true
    }

    /// Compare `candidate` against all active (unexpired) banned records and return the highest
    /// scoring match, if any reaches at least [`MatchConfidence::Possible`].
    #[must_use]
    pub fn find_best_match(
        &self,
        candidate: &PlayerFingerprint,
        matcher: &FingerprintMatcher,
        now_epoch_secs: u64,
    ) -> Option<(&str, MatchBreakdown)> {
        let mut best: Option<(&str, MatchBreakdown)> = None;
        for (id, entry) in &self.records {
            if !entry
                .fp
                .ban_expires_epoch_secs
                .is_some_and(|exp| exp > now_epoch_secs)
            {
                continue;
            }
            let breakdown = matcher.compare(candidate, &entry.fp);
            if breakdown.confidence == MatchConfidence::None {
                continue;
            }
            let replace = best.as_ref().is_none_or(|(_, prev)| {
                breakdown.confidence > prev.confidence
                    || (breakdown.confidence == prev.confidence
                        && breakdown.total_score > prev.total_score)
            });
            if replace {
                best = Some((id.as_str(), breakdown));
            }
        }
        best
    }

    /// Purge records older than retention unless they carry an active (unexpired) ban.
    pub fn purge_expired(&mut self, now_epoch_secs: u64) -> usize {
        let before = self.records.len();
        let retention = self.retention_secs;
        self.records.retain(|_, entry| {
            if let Some(ban_exp) = entry.fp.ban_expires_epoch_secs {
                return ban_exp > now_epoch_secs;
            }
            now_epoch_secs.saturating_sub(entry.fp.last_seen_epoch_secs) < retention
        });
        before.saturating_sub(self.records.len())
    }

    /// Return all active banned records.
    #[must_use]
    pub fn active_bans(&self, now_epoch_secs: u64) -> Vec<(&str, &PlayerFingerprint)> {
        self.records
            .iter()
            .filter(|(_, entry)| {
                entry
                    .fp
                    .ban_expires_epoch_secs
                    .is_some_and(|exp| exp > now_epoch_secs)
            })
            .map(|(k, entry)| (k.as_str(), &entry.fp))
            .collect()
    }

    /// Number of stored records.
    #[must_use]
    pub fn len(&self) -> usize {
        self.records.len()
    }

    /// Returns `true` if no records are stored.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    /// Atomically persist all stored fingerprint records to `path` using a compact, checksummed
    /// binary format (`temp file -> sync_all -> rename`, zero external serializer deps, #82).
    pub fn save_to_path(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        // Write in deterministic order (oldest touch first) so reloads preserve LRU recency.
        let mut ordered: Vec<(&str, &StoredFingerprint)> =
            self.records.iter().map(|(k, v)| (k.as_str(), v)).collect();
        ordered.sort_by(|a, b| {
            a.1.last_touch
                .cmp(&b.1.last_touch)
                .then_with(|| a.0.cmp(b.0))
        });

        let mut payload = Vec::with_capacity(64 + ordered.len() * 128);
        payload.extend_from_slice(STORE_MAGIC);
        payload.extend_from_slice(&STORE_VERSION.to_le_bytes());
        payload.extend_from_slice(&(ordered.len() as u32).to_le_bytes());

        for (id, entry) in ordered {
            let fp = &entry.fp;
            write_str(&mut payload, id);
            match fp.network.ip {
                IpAddr::V4(v4) => {
                    payload.push(4);
                    payload.extend_from_slice(&v4.octets());
                }
                IpAddr::V6(v6) => {
                    payload.push(6);
                    payload.extend_from_slice(&v6.octets());
                }
            }
            match fp.network.asn {
                Some(asn) => {
                    payload.push(1);
                    payload.extend_from_slice(&asn.to_le_bytes());
                }
                None => payload.push(0),
            }
            payload.push(u8::from(fp.network.vpn_or_hosting_asn));
            write_str(&mut payload, &fp.handshake.ja3_hash);
            write_opt_str(&mut payload, fp.handshake.etgold_key.as_deref());
            match fp.clock_skew {
                Some(cs) => {
                    payload.push(1);
                    payload.extend_from_slice(&cs.drift_ppm.to_le_bytes());
                    payload.extend_from_slice(&cs.sample_count.to_le_bytes());
                    payload.extend_from_slice(&cs.confidence.to_le_bytes());
                }
                None => payload.push(0),
            }
            match fp.input_signature {
                Some(sig) => {
                    payload.push(1);
                    payload.extend_from_slice(&sig.angle_step_divisor.to_le_bytes());
                    payload.extend_from_slice(&sig.divisor_confidence.to_le_bytes());
                    payload.extend_from_slice(&sig.median_cmd_interval_ms.to_le_bytes());
                }
                None => payload.push(0),
            }
            write_opt_str(&mut payload, fp.identity.et_guid.as_deref());
            let name_count = fp.identity.names.len().min(MAX_PERSISTED_NAMES);
            payload.extend_from_slice(&(name_count as u16).to_le_bytes());
            for name in fp.identity.names.iter().take(name_count) {
                write_str(&mut payload, name);
            }
            write_opt_str(&mut payload, fp.identity.auth_account.as_deref());
            payload.extend_from_slice(&fp.last_seen_epoch_secs.to_le_bytes());
            match fp.ban_expires_epoch_secs {
                Some(exp) => {
                    payload.push(1);
                    payload.extend_from_slice(&exp.to_le_bytes());
                }
                None => payload.push(0),
            }
            match fp.evidence_clip_id {
                Some(clip_id) => {
                    payload.push(1);
                    payload.extend_from_slice(&clip_id.to_le_bytes());
                }
                None => payload.push(0),
            }
        }

        let checksum = sha256_bytes(&payload);
        payload.extend_from_slice(&checksum);

        let tmp_path = temp_sibling_path(path);
        let write_result = (|| -> io::Result<()> {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(&payload)?;
            file.sync_all()?;
            fs::rename(&tmp_path, path)?;
            Ok(())
        })();
        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
        write_result
    }

    /// Load a persisted [`FingerprintStore`] from `path`, verifying the file magic, version,
    /// field bounds, and trailing SHA-256 integrity digest (#82).
    pub fn load_from_path(
        path: &Path,
        retention_days: u64,
        max_records: usize,
    ) -> io::Result<Self> {
        let raw = fs::read(path)?;
        if raw.len() < 4 + 4 + 4 + 32 {
            return Err(invalid_data("fingerprint store file too short"));
        }
        let body_len = raw.len() - 32;
        let expected_hash = sha256_bytes(&raw[..body_len]);
        if raw[body_len..] != expected_hash {
            return Err(invalid_data("fingerprint store checksum mismatch"));
        }

        let mut cur = ByteCursor::new(&raw[..body_len]);
        if cur.read_bytes(4)? != STORE_MAGIC {
            return Err(invalid_data("fingerprint store bad magic"));
        }
        let version = cur.read_u32()?;
        if version != STORE_VERSION {
            return Err(invalid_data("unsupported fingerprint store version"));
        }
        let count = cur.read_u32()? as usize;
        if count > MAX_PERSISTED_RECORDS {
            return Err(invalid_data("fingerprint store record count exceeds limit"));
        }

        let mut store = Self::with_capacity(retention_days, max_records);
        for _ in 0..count {
            let id = cur.read_string(MAX_PERSISTED_STR_LEN)?;
            let ip = match cur.read_u8()? {
                4 => {
                    let b = cur.read_bytes(4)?;
                    IpAddr::V4(Ipv4Addr::new(b[0], b[1], b[2], b[3]))
                }
                6 => {
                    let b = cur.read_bytes(16)?;
                    let mut octets = [0u8; 16];
                    octets.copy_from_slice(b);
                    IpAddr::V6(Ipv6Addr::from(octets))
                }
                _ => return Err(invalid_data("invalid IP version tag")),
            };
            let asn = match cur.read_u8()? {
                0 => None,
                1 => Some(cur.read_u32()?),
                _ => return Err(invalid_data("invalid ASN option tag")),
            };
            let vpn_or_hosting_asn = cur.read_bool()?;
            let ja3_hash = cur.read_string(MAX_PERSISTED_STR_LEN)?;
            let etgold_key = cur.read_opt_string(MAX_PERSISTED_STR_LEN)?;
            let clock_skew = match cur.read_u8()? {
                0 => None,
                1 => {
                    let drift_ppm = cur.read_f32()?;
                    let sample_count = cur.read_u32()?;
                    let confidence = cur.read_f32()?;
                    if !drift_ppm.is_finite() || !confidence.is_finite() {
                        return Err(invalid_data("non-finite clock skew value"));
                    }
                    Some(ClockSkewSignal {
                        drift_ppm,
                        sample_count,
                        confidence: confidence.clamp(0.0, 1.0),
                    })
                }
                _ => return Err(invalid_data("invalid clock_skew tag")),
            };
            let input_signature = match cur.read_u8()? {
                0 => None,
                1 => {
                    let angle_step_divisor = cur.read_u16()?;
                    let divisor_confidence = cur.read_f32()?;
                    let median_cmd_interval_ms = cur.read_u16()?;
                    if !divisor_confidence.is_finite() {
                        return Err(invalid_data("non-finite divisor confidence"));
                    }
                    Some(InputSignatureSignal {
                        angle_step_divisor,
                        divisor_confidence: divisor_confidence.clamp(0.0, 1.0),
                        median_cmd_interval_ms,
                    })
                }
                _ => return Err(invalid_data("invalid input_signature tag")),
            };
            let et_guid = cur.read_opt_string(MAX_PERSISTED_STR_LEN)?;
            let name_count = usize::from(cur.read_u16()?);
            if name_count > MAX_PERSISTED_NAMES {
                return Err(invalid_data("too many identity names"));
            }
            let mut names = Vec::with_capacity(name_count);
            for _ in 0..name_count {
                names.push(cur.read_string(MAX_PERSISTED_STR_LEN)?);
            }
            let auth_account = cur.read_opt_string(MAX_PERSISTED_STR_LEN)?;
            let last_seen_epoch_secs = cur.read_u64()?;
            let ban_expires_epoch_secs = match cur.read_u8()? {
                0 => None,
                1 => Some(cur.read_u64()?),
                _ => return Err(invalid_data("invalid ban_expires tag")),
            };
            let evidence_clip_id = match cur.read_u8()? {
                0 => None,
                1 => Some(cur.read_u64()?),
                _ => return Err(invalid_data("invalid evidence_clip_id tag")),
            };

            store.upsert(
                id,
                PlayerFingerprint {
                    network: NetworkSignal::new(ip, asn, vpn_or_hosting_asn),
                    handshake: HandshakeSignal {
                        ja3_hash,
                        etgold_key,
                    },
                    clock_skew,
                    input_signature,
                    identity: IdentityHints {
                        et_guid,
                        names,
                        auth_account,
                    },
                    last_seen_epoch_secs,
                    ban_expires_epoch_secs,
                    evidence_clip_id,
                },
            );
        }

        if !cur.is_exhausted() {
            return Err(invalid_data("trailing bytes in fingerprint store"));
        }
        Ok(store)
    }

    /// Load a persisted store from `path`, gracefully falling back to an empty store if the file
    /// does not yet exist or is unreadable/corrupt (#82).
    #[must_use]
    pub fn load_or_default(path: &Path, retention_days: u64, max_records: usize) -> Self {
        match Self::load_from_path(path, retention_days, max_records) {
            Ok(store) => store,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                Self::with_capacity(retention_days, max_records)
            }
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    %err,
                    "failed to load persisted fingerprint store; starting with an empty store"
                );
                Self::with_capacity(retention_days, max_records)
            }
        }
    }
}

/// Standard RFC 2104 HMAC-SHA256 returning the lowercase 64-character hex digest (#82).
#[must_use]
pub fn hmac_sha256_hex(key: &[u8], message: &[u8]) -> String {
    let mut key_block = [0u8; SHA256_BLOCK_SIZE];
    if key.len() > SHA256_BLOCK_SIZE {
        let hashed = sha256_bytes(key);
        key_block[..32].copy_from_slice(&hashed);
    } else {
        key_block[..key.len()].copy_from_slice(key);
    }

    let mut inner = Vec::with_capacity(SHA256_BLOCK_SIZE + message.len());
    for b in key_block {
        inner.push(b ^ 0x36);
    }
    inner.extend_from_slice(message);
    let inner_digest = sha256_bytes(&inner);

    let mut outer = [0u8; SHA256_BLOCK_SIZE + 32];
    for (dst, b) in outer[..SHA256_BLOCK_SIZE].iter_mut().zip(key_block) {
        *dst = b ^ 0x5c;
    }
    outer[SHA256_BLOCK_SIZE..].copy_from_slice(&inner_digest);
    sha256_hex(&outer)
}

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    let hex = sha256_hex(data);
    let bytes = hex.as_bytes();
    let mut out = [0u8; 32];
    for (dst, pair) in out.iter_mut().zip(bytes.as_chunks::<2>().0) {
        *dst = (hex_nibble(pair[0]) << 4) | hex_nibble(pair[1]);
    }
    out
}

fn hex_nibble(b: u8) -> u8 {
    match b {
        b'0'..=b'9' => b - b'0',
        b'a'..=b'f' => b - b'a' + 10,
        b'A'..=b'F' => b - b'A' + 10,
        _ => 0,
    }
}

fn keyed_bucket_hash(secret: &[u8], domain: &str, value: &str) -> String {
    let mut msg = Vec::with_capacity(domain.len() + value.len() + 2);
    msg.extend_from_slice(domain.as_bytes());
    msg.push(0x1F);
    msg.extend_from_slice(value.as_bytes());
    hmac_sha256_hex(secret, &msg)
}

fn invalid_data(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn write_str(out: &mut Vec<u8>, s: &str) {
    let mut end = s.len().min(MAX_PERSISTED_STR_LEN);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let bytes = &s.as_bytes()[..end];
    let len = bytes.len() as u16;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(bytes);
}

fn write_opt_str(out: &mut Vec<u8>, s: Option<&str>) {
    match s {
        Some(val) => {
            out.push(1);
            write_str(out, val);
        }
        None => out.push(0),
    }
}

fn temp_sibling_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "fingerprints".to_owned());
    let pid = std::process::id();
    path.with_file_name(format!("{file_name}.tmp.{pid}"))
}

struct ByteCursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> ByteCursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn is_exhausted(&self) -> bool {
        self.pos == self.data.len()
    }

    fn read_bytes(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| invalid_data("cursor overflow"))?;
        if end > self.data.len() {
            return Err(invalid_data("unexpected EOF in fingerprint store"));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> io::Result<u8> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_bool(&mut self) -> io::Result<bool> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(invalid_data("invalid boolean byte")),
        }
    }

    fn read_u16(&mut self) -> io::Result<u16> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(&mut self) -> io::Result<u32> {
        let b = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_u64(&mut self) -> io::Result<u64> {
        let b = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_f32(&mut self) -> io::Result<f32> {
        let b = self.read_bytes(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_string(&mut self, max_len: usize) -> io::Result<String> {
        let len = usize::from(self.read_u16()?);
        if len > max_len {
            return Err(invalid_data("string length exceeds limit"));
        }
        let bytes = self.read_bytes(len)?;
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| invalid_data("invalid UTF-8 string in fingerprint store"))
    }

    fn read_opt_string(&mut self, max_len: usize) -> io::Result<Option<String>> {
        match self.read_u8()? {
            0 => Ok(None),
            1 => Ok(Some(self.read_string(max_len)?)),
            _ => Err(invalid_data("invalid optional string tag")),
        }
    }
}

/// Helper for tests and diagnostics to verify IPv4/IPv6 prefix masking.
#[must_use]
pub fn ipv4_subnet(a: u8, b: u8, c: u8, d: u8) -> SubnetPrefix {
    SubnetPrefix::from_ip(IpAddr::V4(Ipv4Addr::new(a, b, c, d)))
}

/// Helper for tests and diagnostics to verify IPv6 `/48` prefix masking.
#[must_use]
pub fn ipv6_subnet(v6: Ipv6Addr) -> SubnetPrefix {
    SubnetPrefix::from_ip(IpAddr::V6(v6))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_userinfo(name: &str, guid: &str) -> InfoString {
        let mut info = InfoString::new();
        info.set("name", name).unwrap();
        info.set("rate", "25000").unwrap();
        info.set("cl_guid", guid).unwrap();
        info.set("etVersion", "ET Legacy v2.83.2 linux-x86_64")
            .unwrap();
        info.set("etgold", "0.1.5 1").unwrap();
        info
    }

    fn sample_fingerprint(
        ip_last_octet: u8,
        last_seen: u64,
        ban_exp: Option<u64>,
    ) -> PlayerFingerprint {
        PlayerFingerprint {
            network: NetworkSignal::new(
                IpAddr::V4(Ipv4Addr::new(203, 0, 113, ip_last_octet)),
                Some(64500),
                false,
            ),
            handshake: HandshakeSignal::from_connect(
                &sample_userinfo("Player", "GUID_1234"),
                35,
                210,
            ),
            clock_skew: Some(ClockSkewSignal {
                drift_ppm: 42.0,
                sample_count: 30,
                confidence: 0.95,
            }),
            input_signature: Some(InputSignatureSignal {
                angle_step_divisor: 18,
                divisor_confidence: 0.95,
                median_cmd_interval_ms: 8,
            }),
            identity: IdentityHints {
                et_guid: Some("GUID_1234".to_owned()),
                names: vec!["Player".to_owned()],
                auth_account: None,
            },
            last_seen_epoch_secs: last_seen,
            ban_expires_epoch_secs: ban_exp,
            evidence_clip_id: Some(7),
        }
    }

    #[test]
    fn hmac_sha256_matches_rfc_4231_test_vectors() {
        // RFC 4231 Test Case 1
        assert_eq!(
            hmac_sha256_hex(&[0x0b; 20], b"Hi There"),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        // RFC 4231 Test Case 2
        assert_eq!(
            hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?"),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // RFC 4231 Test Case 3
        assert_eq!(
            hmac_sha256_hex(&[0xaa; 20], &[0xdd; 50]),
            "773ea91e36800e46854db8ebd09181a72959098b3ef8c122d9635514ced565fe"
        );
        // RFC 4231 Test Case 6 (key longer than 64-byte SHA-256 block size)
        assert_eq!(
            hmac_sha256_hex(
                &[0xaa; 131],
                b"Test Using Larger Than Block-Size Key - Hash Key First"
            ),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn clock_skew_survives_client_time_sync_step_corrections() {
        let mut est = ClockSkewEstimator::default();
        // True hardware drift: +1000 ppm (+1 ms per 1000 ms) over 160 s, with a sudden +200 ms
        // time-sync step jump injected midway through the session.
        let mut client_ms = 10_000_i64;
        let mut server_ms = 10_000_i64;
        est.record_sample(server_ms, client_ms);
        for i in 0..80 {
            server_ms += 2000;
            client_ms += 2002; // +1000 ppm
            if i == 40 {
                // Inject sudden client clock time-sync step correction.
                client_ms += 200;
            }
            est.record_sample(server_ms, client_ms);
        }
        let sig = est.estimate().expect("should produce stable skew estimate");
        assert!(
            (sig.drift_ppm - 1000.0).abs() <= 25.0,
            "clock skew drifted from true +1000 ppm: got {}",
            sig.drift_ppm
        );
        assert!(sig.confidence >= 0.8);
    }

    #[test]
    fn wall_clock_packet_cadence_estimates_low_ppm_drift_under_udp_jitter() {
        let mut est = ClockSkewEstimator::default();
        // Simulate 50 Hz client packets (20 ms local cadence) over 100 seconds with realistic
        // +35 ppm crystal drift and 0..8 ms one-sided UDP queueing jitter.
        let true_ppm = 35.0_f64;
        let rate_scale = 1.0 + true_ppm / 1_000_000.0;
        for k in 0..5000_u64 {
            let ideal_server_us = ((k as f64) * 20_000.0 / rate_scale).round() as i64;
            let jitter_us = ((k * 7919) % 8000) as i64;
            est.record_packet_arrival(ideal_server_us + jitter_us, 20_000);
        }
        let sig = est
            .estimate()
            .expect("90+ s wall-clock cadence should produce skew estimate");
        assert!(
            (sig.drift_ppm - 35.0).abs() <= 5.0,
            "wall-clock skew expected ~35 ppm, got {}",
            sig.drift_ppm
        );
        assert!(sig.confidence >= 0.8);
    }

    #[test]
    fn input_signature_detects_raw_step_and_downweights_mouse_accel() {
        // Raw mouse input with constant step = 12 shorts per count.
        let mut raw_est = InputSignatureEstimator::default();
        let mut yaw = 0i32;
        for i in 0..64 {
            yaw += 12 * ((i % 5) + 1);
            raw_est.record_usercmd(i * 8, 0, yaw);
        }
        let raw_sig = raw_est.estimate().expect("raw input signature");
        assert_eq!(raw_sig.angle_step_divisor, 12);
        assert!(raw_sig.divisor_confidence >= 0.9);
        assert_eq!(raw_sig.median_cmd_interval_ms, 8);

        // Mouse smoothing / acceleration producing prime / non-divisible deltas.
        let mut smooth_est = InputSignatureEstimator::default();
        let mut syaw = 0i32;
        let primes = [7, 11, 13, 17, 19, 23, 29, 31, 37, 41, 43, 47];
        for i in 0..64 {
            syaw += primes[i % primes.len()];
            smooth_est.record_usercmd((i as i32) * 8, 0, syaw);
        }
        let smooth_sig = smooth_est.estimate().expect("smoothed input signature");
        assert!(
            smooth_sig.divisor_confidence < 0.25,
            "smoothed input should have low divisor confidence, got {}",
            smooth_sig.divisor_confidence
        );
    }

    #[test]
    fn banned_player_rejoining_with_new_ip_and_guid_is_matched_high_confidence() {
        let banned = PlayerFingerprint {
            network: NetworkSignal::new(
                IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10)),
                Some(64500),
                false,
            ),
            handshake: HandshakeSignal::from_connect(
                &sample_userinfo("Cheater", "OLD_GUID_1111"),
                35,
                210,
            ),
            clock_skew: Some(ClockSkewSignal {
                drift_ppm: 420.0,
                sample_count: 30,
                confidence: 0.95,
            }),
            input_signature: Some(InputSignatureSignal {
                angle_step_divisor: 18,
                divisor_confidence: 0.95,
                median_cmd_interval_ms: 8,
            }),
            identity: IdentityHints {
                et_guid: Some("OLD_GUID_1111".to_owned()),
                names: vec!["Cheater".to_owned()],
                auth_account: None,
            },
            last_seen_epoch_secs: 1_700_000_000,
            ban_expires_epoch_secs: Some(1_800_000_000),
            evidence_clip_id: Some(7),
        };

        // Rejoins from a completely new VPN IP + new GUID + new name, same machine & mouse.
        let rejoined = PlayerFingerprint {
            network: NetworkSignal::new(
                IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77)),
                Some(65001),
                true,
            ),
            handshake: HandshakeSignal::from_connect(
                &sample_userinfo("NewAlias", "FRESH_GUID_9999"),
                40,
                212,
            ),
            clock_skew: Some(ClockSkewSignal {
                drift_ppm: 424.0,
                sample_count: 28,
                confidence: 0.92,
            }),
            input_signature: Some(InputSignatureSignal {
                angle_step_divisor: 18,
                divisor_confidence: 0.92,
                median_cmd_interval_ms: 8,
            }),
            identity: IdentityHints {
                et_guid: Some("FRESH_GUID_9999".to_owned()),
                names: vec!["NewAlias".to_owned()],
                auth_account: None,
            },
            last_seen_epoch_secs: 1_700_005_000,
            ban_expires_epoch_secs: None,
            evidence_clip_id: None,
        };

        let matcher = FingerprintMatcher::default();
        let result = matcher.compare(&rejoined, &banned);
        assert!(result.hard_signal_agreed);
        assert_eq!(result.confidence, MatchConfidence::High);
        // Default policy is flag-only even on High confidence.
        assert_eq!(result.action, FingerprintAction::FlagForReview);

        // Two honest household players on the same IP + default config but different hardware
        // must NEVER reach High confidence.
        let sibling = PlayerFingerprint {
            network: banned.network.clone(),
            handshake: banned.handshake.clone(),
            clock_skew: Some(ClockSkewSignal {
                drift_ppm: -310.0,
                sample_count: 30,
                confidence: 0.95,
            }),
            input_signature: Some(InputSignatureSignal {
                angle_step_divisor: 7,
                divisor_confidence: 0.95,
                median_cmd_interval_ms: 16,
            }),
            identity: IdentityHints::default(),
            last_seen_epoch_secs: 1_700_005_000,
            ban_expires_epoch_secs: None,
            evidence_clip_id: None,
        };
        let sibling_res = matcher.compare(&sibling, &banned);
        assert!(!sibling_res.hard_signal_agreed);
        assert_ne!(sibling_res.confidence, MatchConfidence::High);
    }

    #[test]
    fn shared_ban_dual_shifted_buckets_match_across_boundaries_and_hide_raw_data() {
        let mut banned = sample_fingerprint(10, 1_700_000_000, Some(1_800_000_000));
        // Place clock skew right below the 7.5 ppm primary boundary and cmd interval at 7 ms.
        banned.clock_skew = Some(ClockSkewSignal {
            drift_ppm: 7.4,
            sample_count: 25,
            confidence: 0.9,
        });
        banned.input_signature = Some(InputSignatureSignal {
            angle_step_divisor: 18,
            divisor_confidence: 0.9,
            median_cmd_interval_ms: 7,
        });
        banned.identity.et_guid = Some("SECRET_GUID".to_owned());

        let secret = b"community-banlist-key-v1";
        let export =
            SharedBanEntry::from_fingerprint(&banned, secret, "aimbot clip #42", 1_800_000_000);
        assert!(!export.subnet_hash.contains("203.0.113"));
        assert!(!export.handshake_hash.contains("SECRET_GUID"));

        // Candidate straddles BOTH the 7.5 ppm boundary (7.4 vs 7.6) and the 7->8 ms boundary on
        // a different IP/handshake — dual-shifted buckets must still achieve High confidence!
        let mut boundary_cand = sample_fingerprint(99, 1_700_001_000, None);
        boundary_cand.network =
            NetworkSignal::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 5)), None, true);
        boundary_cand.handshake.ja3_hash = "different_handshake".to_owned();
        boundary_cand.clock_skew = Some(ClockSkewSignal {
            drift_ppm: 7.6,
            sample_count: 25,
            confidence: 0.9,
        });
        boundary_cand.input_signature = Some(InputSignatureSignal {
            angle_step_divisor: 18,
            divisor_confidence: 0.9,
            median_cmd_interval_ms: 8,
        });

        assert_eq!(
            export.match_candidate(&boundary_cand, secret),
            MatchConfidence::High
        );
        assert_eq!(
            export.match_candidate(&banned, b"wrong-key"),
            MatchConfidence::None
        );

        // Retention purges expired non-banned records while preserving active bans.
        let mut store = FingerprintStore::new(DEFAULT_RETENTION_DAYS);
        store.upsert("banned_1", banned.clone());
        let mut honest = banned;
        honest.ban_expires_epoch_secs = None;
        honest.last_seen_epoch_secs = 1_700_000_000;
        store.upsert("honest_old", honest);
        let purged = store.purge_expired(1_700_000_000 + DEFAULT_RETENTION_DAYS * SECS_PER_DAY + 1);
        assert_eq!(purged, 1);
        assert_eq!(store.len(), 1);
        assert_eq!(store.active_bans(1_750_000_000).len(), 1);
    }

    #[test]
    fn fingerprint_store_enforces_lru_cap_preserving_active_bans() {
        let mut store = FingerprintStore::with_capacity(DEFAULT_RETENTION_DAYS, 3);
        store.upsert(
            "ban_oldest",
            sample_fingerprint(1, 1_000, Some(9_999_999_999)),
        );
        store.upsert("unbanned_1", sample_fingerprint(2, 2_000, None));
        store.upsert("unbanned_2", sample_fingerprint(3, 3_000, None));
        assert_eq!(store.len(), 3);

        // Inserting a 4th record must evict `unbanned_1`, NEVER `ban_oldest`.
        store.upsert("unbanned_3", sample_fingerprint(4, 4_000, None));
        assert_eq!(store.len(), 3);
        assert!(store.get("ban_oldest").is_some());
        assert!(store.get("unbanned_1").is_none());
        assert!(store.get("unbanned_2").is_some());
        assert!(store.get("unbanned_3").is_some());
    }

    #[test]
    fn fingerprint_store_persists_atomically_and_handles_missing_or_corrupt_files() {
        let base = std::env::temp_dir().join(format!(
            "etgold_fp_test_{}_{}",
            std::process::id(),
            1_700_000_123_u64
        ));
        let _ = fs::remove_dir_all(&base);
        let path = FingerprintStore::default_store_path(&base);

        // Missing file loads cleanly as empty via load_or_default.
        let empty = FingerprintStore::load_or_default(&path, DEFAULT_RETENTION_DAYS, 128);
        assert!(empty.is_empty());

        let mut store = FingerprintStore::with_capacity(DEFAULT_RETENTION_DAYS, 128);
        let v4_fp = sample_fingerprint(10, 1_700_000_000, Some(1_800_000_000));
        let mut v6_fp = sample_fingerprint(11, 1_700_000_500, None);
        v6_fp.network = NetworkSignal::new(
            IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 1, 2, 3, 4, 5, 6)),
            None,
            true,
        );
        v6_fp.identity.auth_account = Some("acct_42".to_owned());
        store.upsert("rec_v4", v4_fp.clone());
        store.upsert("rec_v6", v6_fp.clone());

        store.save_to_path(&path).expect("save store");
        let loaded = FingerprintStore::load_from_path(&path, DEFAULT_RETENTION_DAYS, 128)
            .expect("reload store");
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.get("rec_v4"), Some(&v4_fp));
        assert_eq!(loaded.get("rec_v6"), Some(&v6_fp));

        // Corrupt the file and verify strict rejection + graceful load_or_default fallback.
        let mut corrupt = fs::read(&path).unwrap();
        corrupt[10] ^= 0xFF;
        fs::write(&path, &corrupt).unwrap();
        assert!(FingerprintStore::load_from_path(&path, DEFAULT_RETENTION_DAYS, 128).is_err());
        let recovered = FingerprintStore::load_or_default(&path, DEFAULT_RETENTION_DAYS, 128);
        assert!(recovered.is_empty());

        let _ = fs::remove_dir_all(&base);
    }
}
