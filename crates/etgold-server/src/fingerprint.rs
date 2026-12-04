//! Passive server-side player fingerprinting, weighted similarity matching, privacy retention,
//! disk persistence, and RFC 2104 HMAC-SHA256 shared ban lists.
//!
//! No client-side probing and no login requirement: every signal is observed passively from
//! packets the server already receives.

mod matcher;
mod shared_ban;
mod signals;
mod store;
#[cfg(test)]
mod tests;

pub use matcher::{FingerprintAction, FingerprintMatcher, MatchBreakdown, MatchConfidence};
pub use shared_ban::{
    PrecomputedCandidateHmac, SharedBanEntry, find_best_shared_ban_match, hmac_sha256_hex,
};
pub use signals::{
    CLOCK_SKEW_BIN_US, CLOCK_SKEW_MAX_WINDOW_US, CLOCK_SKEW_MIN_WINDOW_US, ClockSkewEstimator,
    ClockSkewSignal, FINGERPRINT_EVAL_STAGGER_STEP, HandshakeSignal, IdentityHints,
    InputSignatureEstimator, InputSignatureSignal, MAX_FINGERPRINT_EVALS_PER_TICK,
    MIN_CLOCK_SKEW_SAMPLES, MIN_INPUT_SIGNATURE_SAMPLES, NetworkSignal, PlayerFingerprint,
    SubnetPrefix, ipv4_subnet, ipv6_subnet, staggered_fingerprint_eval_delay,
};
pub use store::{
    DEFAULT_MAX_FINGERPRINT_RECORDS, DEFAULT_RETENTION_DAYS, FingerprintPersistWorker,
    FingerprintStore, PRIVACY_DISCLOSURE_NOTICE, SECS_PER_DAY,
};
