//! Weighted similarity matching for server-side player fingerprints.

use serde::{Deserialize, Serialize};

use super::signals::PlayerFingerprint;

/// Confidence tier of a fingerprint match against a banned player.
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

/// Weighted similarity matcher enforcing the false-positive guard:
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
