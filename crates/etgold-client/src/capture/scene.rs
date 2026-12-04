//! Batch scene renderer (`--scene <file.toml>`) state machine, cvar baseline restore, and
//! latched/reload cvar detection.

use std::path::PathBuf;

use etgold_cgame::ScenePlan;

mod baseline;
mod reload;
mod runner;

pub(super) use self::baseline::{CvarReloadPolicy, classify_cvar_change};
pub(super) use self::runner::{
    SceneBatchCtx, SceneRunnerState, scene_batch_system, scene_pose_transform,
};

/// Validated `--scene` launch payload stored on [`crate::LaunchArgs`].
#[derive(Debug, Clone)]
pub(crate) struct SceneLaunchConfig {
    pub source_path: PathBuf,
    pub out_dir: PathBuf,
    pub plan: ScenePlan,
}

/// Active camera pose & FOV override for the current scene shot (ET Z-up coordinates).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ActiveScenePose {
    pub pos: glam::Vec3,
    pub look: Option<glam::Vec3>,
    pub angles: Option<glam::Vec3>,
    pub fov_deg: Option<f32>,
}
