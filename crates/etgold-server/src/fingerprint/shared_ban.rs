//! Privacy-preserving RFC 2104 HMAC-SHA256 shared ban list entries and batch matching.

use etgold_vfs::{sha256_bytes, sha256_hex};
use serde::{Deserialize, Serialize};

use super::matcher::MatchConfidence;
use super::signals::PlayerFingerprint;

const SHA256_BLOCK_SIZE: usize = 64;

/// Keyed-hash shared ban entry: contains ONLY RFC 2104 HMAC-SHA256 digests of dual-shifted
/// quantised signal buckets and optional evidence clip metadata — raw IPs, GUIDs, and raw signals
/// NEVER leave the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedBanEntry {
    pub subnet_hash: String,
    pub handshake_hash: String,
    /// Dual-shifted `[primary, half_shifted]` HMAC-SHA256 hashes of quantised clock-skew buckets
    /// so values near a 15 ppm boundary match reliably across servers.
    pub clock_skew_hashes: Option<[String; 2]>,
    /// Dual-shifted `[primary, half_shifted]` HMAC-SHA256 hashes of
    /// `(angle_step_divisor, cmd_interval_bucket)` so `±1 ms` jitter matches reliably.
    pub input_step_hashes: Option<[String; 2]>,
    pub evidence_clip_id: Option<u64>,
    pub reason: String,
    pub expires_epoch_secs: u64,
}

/// Precomputed RFC 2104 HMAC-SHA256 bucket digests for a single candidate [`PlayerFingerprint`]
/// under a community `shared_secret`.
///
/// Computing this once before scanning a slice of [`SharedBanEntry`] avoids recomputing 4–6
/// HMAC-SHA256 digests per entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrecomputedCandidateHmac {
    pub subnet_hash: String,
    pub handshake_hash: String,
    pub clock_skew_hashes: Option<[String; 2]>,
    pub input_step_hashes: Option<[String; 2]>,
}

impl PrecomputedCandidateHmac {
    /// Compute all keyed bucket hashes for `candidate` under `shared_secret` once.
    #[must_use]
    pub fn new(candidate: &PlayerFingerprint, shared_secret: &[u8]) -> Self {
        let subnet_hash = keyed_bucket_hash(
            shared_secret,
            "subnet",
            &candidate.network.subnet.to_bucket_string(),
        );
        let handshake_hash =
            keyed_bucket_hash(shared_secret, "handshake", &candidate.handshake.ja3_hash);
        let clock_skew_hashes = candidate
            .clock_skew
            .filter(|c| c.confidence >= 0.4)
            .map(|c| {
                let [b0, b1] = c.quantised_buckets();
                [
                    keyed_bucket_hash(shared_secret, "clock_ppm_a", &b0.to_string()),
                    keyed_bucket_hash(shared_secret, "clock_ppm_b", &b1.to_string()),
                ]
            });
        let input_step_hashes = candidate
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
        }
    }
}

impl SharedBanEntry {
    /// Export `fp` into a privacy-preserving [`SharedBanEntry`] keyed with `shared_secret` using
    /// standard RFC 2104 HMAC-SHA256 and dual-shifted overlapping buckets.
    #[must_use]
    pub fn from_fingerprint(
        fp: &PlayerFingerprint,
        shared_secret: &[u8],
        reason: impl Into<String>,
        expires_epoch_secs: u64,
    ) -> Self {
        let hashes = PrecomputedCandidateHmac::new(fp, shared_secret);
        Self {
            subnet_hash: hashes.subnet_hash,
            handshake_hash: hashes.handshake_hash,
            clock_skew_hashes: hashes.clock_skew_hashes,
            input_step_hashes: hashes.input_step_hashes,
            evidence_clip_id: fp.evidence_clip_id,
            reason: reason.into(),
            expires_epoch_secs,
        }
    }

    /// Match a precomputed candidate digest against this imported shared ban entry without
    /// recomputing HMAC-SHA256 digests.
    #[must_use]
    pub fn match_precomputed(&self, cand: &PrecomputedCandidateHmac) -> MatchConfidence {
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

    /// Match a local `candidate` fingerprint against this imported shared ban entry using
    /// `shared_secret`, enforcing the same hard-signal requirement for [`MatchConfidence::High`].
    #[must_use]
    pub fn match_candidate(
        &self,
        candidate: &PlayerFingerprint,
        shared_secret: &[u8],
    ) -> MatchConfidence {
        let cand = PrecomputedCandidateHmac::new(candidate, shared_secret);
        self.match_precomputed(&cand)
    }
}

/// Scan `entries` against `candidate` using a single [`PrecomputedCandidateHmac`] pass, skipping
/// expired entries (`expires_epoch_secs <= now_epoch_secs`) and returning the highest-confidence
/// match (short-circuiting on the first [`MatchConfidence::High`]).
#[must_use]
pub fn find_best_shared_ban_match<'a>(
    entries: &'a [SharedBanEntry],
    candidate: &PlayerFingerprint,
    shared_secret: &[u8],
    now_epoch_secs: u64,
) -> Option<(&'a SharedBanEntry, MatchConfidence)> {
    if entries.is_empty() {
        return None;
    }
    let precomputed = PrecomputedCandidateHmac::new(candidate, shared_secret);
    let mut best: Option<(&'a SharedBanEntry, MatchConfidence)> = None;
    for entry in entries {
        if entry.expires_epoch_secs <= now_epoch_secs {
            continue;
        }
        let confidence = entry.match_precomputed(&precomputed);
        if confidence == MatchConfidence::None {
            continue;
        }
        if best.is_none_or(|(_, prev)| confidence > prev) {
            best = Some((entry, confidence));
            if confidence == MatchConfidence::High {
                break;
            }
        }
    }
    best
}

/// Standard RFC 2104 HMAC-SHA256 returning the lowercase 64-character hex digest.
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

fn keyed_bucket_hash(secret: &[u8], domain: &str, value: &str) -> String {
    let mut msg = Vec::with_capacity(domain.len() + value.len() + 2);
    msg.extend_from_slice(domain.as_bytes());
    msg.push(0x1F);
    msg.extend_from_slice(value.as_bytes());
    hmac_sha256_hex(secret, &msg)
}
