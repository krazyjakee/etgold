//! Bevy-free parser, validator, manifest formatter, and `scene_shot` snippet builder for
//! `--scene <file.toml>` batch rendering.
//!
//! All spatial coordinates (`pos`, `look`, `angles`) remain strictly in **id Tech 3 Z-up**
//! space (`+X` East, `+Y` North, `+Z` Up). Scene files are treated as untrusted input: byte
//! size, shot/variant/cvar counts, resolution bounds, identifiers, and numeric finiteness are
//! validated with hard caps before any renderer or filesystem action runs.

mod manifest;
mod state;
#[cfg(test)]
mod tests;
mod types;
mod validate;

pub use manifest::{
    SceneManifest, SceneManifestEntry, format_scene_shot_toml, vertical_fov_rad_to_et_fov_deg,
};
pub use state::{
    MAX_BRUSH_TARGET_LEN, MAX_SCENE_BRUSH_OVERRIDES, SceneAvalancheState, SceneBrushOverride,
    SceneEventState, SceneFogState, ScenePickupState, SceneScenarioTeam, SceneSpanState,
    SceneTrainPosition, parse_avalanche_state_str, parse_cutscene_str, parse_span_state_str,
    parse_train_position_str, validate_brush_target,
};
pub use types::{
    DEFAULT_SETTLE_FRAMES, MAX_CVAR_NAME_LEN, MAX_CVAR_VALUE_LEN, MAX_CVARS_PER_SCOPE,
    MAX_FIXED_STEP_MS, MAX_IDENT_LEN, MAX_SCENE_FILE_BYTES, MAX_SCENE_FOV_DEG, MAX_SCENE_HEIGHT,
    MAX_SCENE_RENDERS, MAX_SCENE_SHOTS, MAX_SCENE_TIME_MS, MAX_SCENE_WIDTH, MAX_SETTLE_DELAY_SECS,
    MAX_SETTLE_FRAMES, MAX_VARIANTS_PER_SHOT, MIN_FIXED_STEP_MS, MIN_SCENE_FOV_DEG,
    MIN_SCENE_HEIGHT, MIN_SCENE_WIDTH, SCENE_SHOT_LOOK_DISTANCE, SceneCvarValue, ScenePlan,
    ScenePlanError, ScenePreset, SceneRenderItem, SceneSettle, SceneShot, SceneTime, SceneTimeMode,
};
pub use validate::{angles_to_look_et, is_valid_scene_ident};
