//! Per-frame character animation: lerp frames, `CG_PlayerAngles`, lean, ragdoll hand-off,
//! CPU/GPU skinning and tag placement of attachments and weapon sockets.

mod attachments;
mod pose_eval;
mod skinning;
#[cfg(test)]
mod tests;

#[cfg(test)]
pub(super) use attachments::should_disable_rig_shadows;
#[cfg(test)]
pub(super) use pose_eval::{PoseEvalJob, evaluate_pose_jobs};
pub use skinning::animate_characters_system;
