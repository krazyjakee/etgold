//! Server-side cheat detection signals, rolling server demo buffer with incident evidence clips,
//! and admin review / vote-kick scaling tools.
//!
//! Design principle: statistical suspicion signals **only flag players for human admin review**
//! and NEVER auto-ban.

mod admin_review;
mod demo_buffer;
mod suspicion;
#[cfg(test)]
mod tests;

pub use admin_review::{
    AdminReviewState, FlaggedPlayerEntry, MAX_ADMIN_CLIPS, scaled_votekick_threshold,
    suspicion_scaled_votekick_threshold,
};
pub use demo_buffer::{
    DEFAULT_DEMO_BUFFER_FRAMES, DEFAULT_DEMO_BUFFER_MAX_BYTES, DEFAULT_DEMO_KEYFRAME_INTERVAL,
    DemoEntityPose, DemoPlayerPose, EvidenceClip, RollingDemoBuffer, ServerDemoFrame,
};
pub use suspicion::{
    AIM_SNAP_THRESHOLD_DEG, DEFAULT_SUSPICION_DECAY_PER_SEC, DEFAULT_SUSPICION_FLAG_THRESHOLD,
    MIN_STAT_SAMPLE_SHOTS, PlayerSuspicionProfile, STAT_ANOMALY_COOLDOWN_MS, SUBHUMAN_REACTION_MS,
    ServerCombatBaseline, SuspicionEvent, SuspicionSignalKind, SuspicionTracker,
};
