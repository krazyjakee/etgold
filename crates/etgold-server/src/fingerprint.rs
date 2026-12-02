//! Passive server-side player fingerprinting, weighted similarity matching, privacy retention,
//! and keyed-hash shared ban lists (plan §10.5.1–§10.5.2, issue #55).
//!
//! No client-side probing and no login requirement: every signal is observed passively from
//! packets the server already receives.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use etgold_cvar::InfoString;
use etgold_vfs::sha256_hex;
use serde::{Deserialize, Serialize};

/// Default per-server fingerprint retention period (90 days, plan §10.5.2).
pub const DEFAULT_RETENTION_DAYS: u64 = 90;
/// Seconds per day.
pub const SECS_PER_DAY: u64 = 86_400;
/// Minimum clock-skew delta samples required before clock skew receives matching weight.
pub const MIN_CLOCK_SKEW_SAMPLES: usize = 12;
/// Minimum non-zero angular deltas required before input signature receives matching weight.
pub const MIN_INPUT_SIGNATURE_SAMPLES: usize = 32;
/// Standard disclosure text surfaced in server info / operator docs (§10.5.2).
pub const PRIVACY_DISCLOSURE_NOTICE: &str = "This server records passive connection and input \
    fingerprints (network prefix, handshake metadata, clock drift, and input step signature) for \
    anti-cheat and ban enforcement. Records are retained for up to 90 days (or until ban expiry) \
    and shared ban lists contain only keyed hashes, never raw data.";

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

/// Robust crystal-oscillator clock-skew estimator (ppm drift) resilient to client time-sync step
/// corrections (plan §10.5.1, issue #55).
///
/// Rather than fitting a naive linear slope across raw `(server_ms, client_ms)` pairs (which breaks
/// whenever the client applies a step time-sync adjustment), this estimator tracks consecutive
/// interval slopes `(Δclient - Δserver) / Δserver` over clean intervals (rejecting step jumps where
/// `|Δclient - Δserver| > 15 ms` per interval) and takes the median slope in parts-per-million.
#[derive(Debug, Clone, Default)]
pub struct ClockSkewEstimator {
    last_sample: Option<(i64, i64)>,
    ppm_samples: Vec<f64>,
}

impl ClockSkewEstimator {
    /// Feed an observed `(server_ms, client_cmd_ms)` timestamp pair.
    pub fn record_sample(&mut self, server_ms: i64, client_ms: i64) {
        if let Some((prev_srv, prev_cli)) = self.last_sample {
            let ds = server_ms - prev_srv;
            let dc = client_ms - prev_cli;
            // Require a meaningful observation interval (at least 1000 ms) to suppress quantization
            // noise, and reject step jumps (> 15 ms drift in one interval = time-sync correction).
            if (1000..=30_000).contains(&ds) {
                let drift_ms = dc - ds;
                if drift_ms.abs() <= 15 {
                    let ppm = (drift_ms as f64 / ds as f64) * 1_000_000.0;
                    if self.ppm_samples.len() < 512 {
                        self.ppm_samples.push(ppm);
                    }
                }
                self.last_sample = Some((server_ms, client_ms));
            } else if !(0..=30_000).contains(&ds) {
                self.last_sample = Some((server_ms, client_ms));
            }
        } else {
            self.last_sample = Some((server_ms, client_ms));
        }
    }

    /// Estimate the clock skew in ppm along with a confidence score (`0.0..=1.0`).
    #[must_use]
    pub fn estimate(&self) -> Option<ClockSkewSignal> {
        if self.ppm_samples.len() < MIN_CLOCK_SKEW_SAMPLES {
            return None;
        }
        let mut sorted = self.ppm_samples.clone();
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
        let confidence = (1.0 - (iqr / 200.0)).clamp(0.1, 1.0) as f32;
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
    /// Number of clean intervals contributing to the estimate.
    pub sample_count: u32,
    /// Stability confidence in `0.0..=1.0`.
    pub confidence: f32,
}

impl ClockSkewSignal {
    /// Quantise drift to 15 ppm buckets for keyed-hash export.
    #[must_use]
    pub fn quantised_bucket(&self) -> i32 {
        (self.drift_ppm / 15.0).round() as i32
    }
}

/// Passive input-signature estimator tracking smallest 16-bit angle-delta step (sensitivity × mouse
/// resolution) and command-interval cadence, while detecting mouse smoothing / acceleration so
/// smoothed inputs automatically reduce divisor weight (§10.5.1, issue #55).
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
        // Find the largest candidate step `g` in `2..=256` that divides >= 85% of observed deltas
        // (robust to occasional rounding +/- 1 LSB, unlike strict mathematical GCD which collapses
        // to 1 on a single outlier).
        let total = self.nonzero_angle_deltas.len() as f32;
        let mut best_step = 1u16;
        let mut best_fit = 0.0f32;
        for candidate in (2u16..=256).rev() {
            let matching = self
                .nonzero_angle_deltas
                .iter()
                .filter(|&&d| {
                    let rem = d % candidate;
                    rem == 0 || rem == 1 || rem == candidate - 1
                })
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

/// Keyed-hash shared ban entry (§10.5.2): contains ONLY keyed hashes of quantised signal buckets
/// and optional evidence clip metadata — raw IPs, GUIDs, and raw signals NEVER leave the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedBanEntry {
    pub subnet_hash: String,
    pub handshake_hash: String,
    pub clock_skew_hash: Option<String>,
    pub input_step_hash: Option<String>,
    pub evidence_clip_id: Option<u64>,
    pub reason: String,
    pub expires_epoch_secs: u64,
}

impl SharedBanEntry {
    /// Export `fp` into a privacy-preserving [`SharedBanEntry`] keyed with `shared_secret`.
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
        let clock_skew_hash = fp.clock_skew.filter(|c| c.confidence >= 0.4).map(|c| {
            keyed_bucket_hash(
                shared_secret,
                "clock_ppm",
                &c.quantised_bucket().to_string(),
            )
        });
        let input_step_hash = fp
            .input_signature
            .filter(|i| i.angle_step_divisor >= 2 && i.divisor_confidence >= 0.5)
            .map(|i| {
                keyed_bucket_hash(
                    shared_secret,
                    "input_step",
                    &format!("{}:{}", i.angle_step_divisor, i.median_cmd_interval_ms),
                )
            });

        Self {
            subnet_hash,
            handshake_hash,
            clock_skew_hash,
            input_step_hash,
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
        if let (Some(a), Some(b)) = (&cand.clock_skew_hash, &self.clock_skew_hash)
            && a == b
        {
            hard_matches += 1;
        }
        if let (Some(a), Some(b)) = (&cand.input_step_hash, &self.input_step_hash)
            && a == b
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

/// Per-server fingerprint store enforcing the configurable retention policy (default 90 days,
/// keeping banned records until ban expiry per §10.5.2).
#[derive(Debug)]
pub struct FingerprintStore {
    retention_secs: u64,
    records: HashMap<String, PlayerFingerprint>,
}

impl Default for FingerprintStore {
    fn default() -> Self {
        Self::new(DEFAULT_RETENTION_DAYS)
    }
}

impl FingerprintStore {
    /// Create a new [`FingerprintStore`] with the given retention window in days.
    #[must_use]
    pub fn new(retention_days: u64) -> Self {
        Self {
            retention_secs: retention_days.max(1).saturating_mul(SECS_PER_DAY),
            records: HashMap::new(),
        }
    }

    /// Insert or update a player fingerprint record under a server-local record ID.
    pub fn upsert(&mut self, record_id: impl Into<String>, fp: PlayerFingerprint) {
        self.records.insert(record_id.into(), fp);
    }

    /// Purge records older than retention unless they carry an active (unexpired) ban.
    pub fn purge_expired(&mut self, now_epoch_secs: u64) -> usize {
        let before = self.records.len();
        let retention = self.retention_secs;
        self.records.retain(|_, fp| {
            if let Some(ban_exp) = fp.ban_expires_epoch_secs {
                return ban_exp > now_epoch_secs;
            }
            now_epoch_secs.saturating_sub(fp.last_seen_epoch_secs) < retention
        });
        before.saturating_sub(self.records.len())
    }

    /// Return all active banned records.
    #[must_use]
    pub fn active_bans(&self, now_epoch_secs: u64) -> Vec<(&str, &PlayerFingerprint)> {
        self.records
            .iter()
            .filter(|(_, fp)| {
                fp.ban_expires_epoch_secs
                    .is_some_and(|exp| exp > now_epoch_secs)
            })
            .map(|(k, fp)| (k.as_str(), fp))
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
}

fn keyed_bucket_hash(secret: &[u8], domain: &str, value: &str) -> String {
    let mut buf = Vec::with_capacity(secret.len() + domain.len() + value.len() + 4);
    buf.extend_from_slice(secret);
    buf.push(0x1F);
    buf.extend_from_slice(domain.as_bytes());
    buf.push(0x1F);
    buf.extend_from_slice(value.as_bytes());
    sha256_hex(&buf)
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

    #[test]
    fn clock_skew_survives_client_time_sync_step_corrections() {
        let mut est = ClockSkewEstimator::default();
        // True hardware drift: +1000 ppm (+1 ms per 1000 ms), with a sudden +200 ms time-sync
        // jump injected midway through the session.
        let mut client_ms = 10_000_i64;
        let mut server_ms = 10_000_i64;
        est.record_sample(server_ms, client_ms);
        for i in 0..24 {
            server_ms += 2000;
            client_ms += 2002; // +1000 ppm
            if i == 10 {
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
    fn shared_ban_keyed_hashes_match_only_with_shared_key_and_hide_raw_data() {
        let banned = PlayerFingerprint {
            network: NetworkSignal::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 10)), None, false),
            handshake: HandshakeSignal::from_connect(
                &sample_userinfo("Bad", "SECRET_GUID"),
                30,
                200,
            ),
            clock_skew: Some(ClockSkewSignal {
                drift_ppm: 420.0,
                sample_count: 25,
                confidence: 0.9,
            }),
            input_signature: Some(InputSignatureSignal {
                angle_step_divisor: 18,
                divisor_confidence: 0.9,
                median_cmd_interval_ms: 8,
            }),
            identity: IdentityHints {
                et_guid: Some("SECRET_GUID".to_owned()),
                names: vec!["Bad".to_owned()],
                auth_account: None,
            },
            last_seen_epoch_secs: 1_700_000_000,
            ban_expires_epoch_secs: Some(1_800_000_000),
            evidence_clip_id: Some(42),
        };

        let secret = b"community-banlist-key-v1";
        let export =
            SharedBanEntry::from_fingerprint(&banned, secret, "aimbot clip #42", 1_800_000_000);
        assert!(!export.subnet_hash.contains("203.0.113"));
        assert!(!export.handshake_hash.contains("SECRET_GUID"));

        assert_eq!(
            export.match_candidate(&banned, secret),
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
}
