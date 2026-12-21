use std::collections::BTreeMap;
use std::path::PathBuf;

use glam::Vec3;
use serde::Deserialize;
use thiserror::Error;

use crate::scene_entities::{
    MAX_SCENE_DLIGHTS, MAX_SCENE_EFFECTS, MAX_SCENE_EFFECTS_PER_SEC, MAX_SCENE_ENTITIES,
    MAX_SCENE_MODELS, MAX_SCENE_PLAYERS, SceneEntity, SceneWeather,
};

/// Maximum accepted `.toml` scene file size (1 MiB) to guard against OOM on untrusted input.
pub const MAX_SCENE_FILE_BYTES: usize = 1024 * 1024;
/// Maximum number of `[[shot]]` entries in one scene file.
pub const MAX_SCENE_SHOTS: usize = 256;
/// Maximum number of variants in one `[shot.variants]` table.
pub const MAX_VARIANTS_PER_SHOT: usize = 32;
/// Maximum total rendered images (sum of `max(1, shot.variants.len())`) in one scene run.
pub const MAX_SCENE_RENDERS: usize = 512;
/// Maximum cvar overrides allowed in a single cvar table (top-level, shot, or variant).
pub const MAX_CVARS_PER_SCOPE: usize = 128;
/// Maximum byte length of a single cvar name.
pub const MAX_CVAR_NAME_LEN: usize = 128;
/// Maximum byte length of a single cvar string value.
pub const MAX_CVAR_VALUE_LEN: usize = 1024;
/// Maximum byte length of a shot name, variant name, or map name.
pub const MAX_IDENT_LEN: usize = 96;
/// Minimum allowed output width in pixels.
pub const MIN_SCENE_WIDTH: u32 = 320;
/// Maximum allowed output width in pixels (8K UHD).
pub const MAX_SCENE_WIDTH: u32 = 7680;
/// Minimum allowed output height in pixels.
pub const MIN_SCENE_HEIGHT: u32 = 240;
/// Maximum allowed output height in pixels (8K UHD).
pub const MAX_SCENE_HEIGHT: u32 = 4320;
/// Default minimum rendered frames after a map/shot is ready before capture.
pub const DEFAULT_SETTLE_FRAMES: u32 = 16;
/// Maximum allowed `[settle] frames`.
pub const MAX_SETTLE_FRAMES: u32 = 600;
/// Maximum allowed `[settle] delay_secs`.
pub const MAX_SETTLE_DELAY_SECS: f64 = 60.0;
/// Minimum allowed shot horizontal 4:3 FOV (degrees).
pub const MIN_SCENE_FOV_DEG: f32 = 10.0;
/// Maximum allowed shot horizontal 4:3 FOV (degrees).
pub const MAX_SCENE_FOV_DEG: f32 = 170.0;
/// Maximum allowed `[time]` timestamp (`frozen_ms` or `start_ms`: 24 hours in milliseconds).
pub const MAX_SCENE_TIME_MS: u64 = 86_400_000;
/// Minimum allowed `[time] fixed_step_ms` (1 ms per frame).
pub const MIN_FIXED_STEP_MS: u32 = 1;
/// Maximum allowed `[time] fixed_step_ms` (1000 ms per frame).
pub const MAX_FIXED_STEP_MS: u32 = 1000;
/// Forward distance (in ET units) used for `angles -> look` and `scene_shot` output.
pub const SCENE_SHOT_LOOK_DISTANCE: f32 = 256.0;

/// Errors produced while loading, parsing, or validating a `--scene` TOML file.
#[derive(Debug, Error)]
pub enum ScenePlanError {
    /// Reading the scene file from disk failed.
    #[error("failed to read scene file '{}': {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// Scene file exceeds [`MAX_SCENE_FILE_BYTES`].
    #[error("scene file is too large ({bytes} bytes; max {max_bytes} bytes)")]
    FileTooLarge { bytes: u64, max_bytes: usize },
    /// TOML syntax, type, or unknown-field error.
    #[error("TOML parse error: {0}")]
    TomlParse(String),
    /// Unknown `preset` value.
    #[error("invalid preset '{0}' (expected 'etgold' or 'classic')")]
    InvalidPreset(String),
    /// Window dimensions outside supported bounds.
    #[error(
        "invalid resolution {width:?}x{height:?} (width must be {MIN_SCENE_WIDTH}..={MAX_SCENE_WIDTH}, height must be {MIN_SCENE_HEIGHT}..={MAX_SCENE_HEIGHT})"
    )]
    InvalidResolution {
        width: Option<u32>,
        height: Option<u32>,
    },
    /// Invalid `out` directory path (empty, control chars, or `..` traversal).
    #[error("invalid out directory '{0}'")]
    InvalidOutPath(String),
    /// Invalid `[settle]` parameters.
    #[error("invalid [settle] configuration: {0}")]
    InvalidSettle(String),
    /// Invalid `[time]` parameters.
    #[error("invalid [time] configuration: {0}")]
    InvalidTime(String),
    /// No `[[shot]]` entries present.
    #[error("scene file must define at least one [[shot]]")]
    EmptyShots,
    /// Too many `[[shot]]` entries.
    #[error("too many [[shot]] entries ({count}; max {max})")]
    TooManyShots { count: usize, max: usize },
    /// Too many variants on a single shot.
    #[error("shot '{shot}' defines too many variants ({count}; max {max})")]
    TooManyVariants {
        shot: String,
        count: usize,
        max: usize,
    },
    /// Total expanded renders exceeds [`MAX_SCENE_RENDERS`].
    #[error("scene expands to too many renders ({count}; max {max})")]
    TooManyRenders { count: usize, max: usize },
    /// Too many cvars in a single scope.
    #[error("too many cvars in {scope} ({count}; max {max})")]
    TooManyCvars {
        scope: String,
        count: usize,
        max: usize,
    },
    /// Invalid shot or variant identifier (empty, too long, or path traversal).
    #[error(
        "invalid {kind} name '{value}' (use 1..={MAX_IDENT_LEN} ASCII letters, digits, '_', '-', or non-leading '.'; no '/', '\\\\', or '..')"
    )]
    InvalidIdentifier { kind: &'static str, value: String },
    /// Neither top-level `map` nor per-shot `map` was provided.
    #[error("shot '{shot}' has no map (set top-level 'map' or per-shot 'map')")]
    MissingMap { shot: String },
    /// Map name is invalid or attempts path traversal.
    #[error("shot '{shot}' has invalid map name '{value}'")]
    InvalidMapName { shot: String, value: String },
    /// A 3D vector contains NaN or infinity.
    #[error("shot '{shot}' has non-finite '{field}' vector")]
    InvalidVector { shot: String, field: &'static str },
    /// Both `look` and `angles` were specified on the same shot.
    #[error("shot '{shot}' specifies both 'look' and 'angles' (choose one)")]
    ConflictingPose { shot: String },
    /// `look` coincides with `pos`.
    #[error("shot '{shot}' has 'look' equal to 'pos'")]
    DegenerateLook { shot: String },
    /// `fov` is non-finite or out of range.
    #[error(
        "shot '{shot}' has invalid fov {value} (expected {MIN_SCENE_FOV_DEG}..={MAX_SCENE_FOV_DEG})"
    )]
    InvalidFov { shot: String, value: f32 },
    /// Invalid cvar name.
    #[error("invalid cvar name '{name}' in {scope}")]
    InvalidCvarName { scope: String, name: String },
    /// Scene attempted to override a forbidden filesystem cvar.
    #[error("cvar '{name}' in {scope} cannot be set from a scene file")]
    ForbiddenCvar { scope: String, name: String },
    /// Invalid cvar value.
    #[error("invalid value for cvar '{name}' in {scope}: {reason}")]
    InvalidCvarValue {
        scope: String,
        name: String,
        reason: String,
    },
    /// Two shots/variants resolve to the same output PNG filename.
    #[error("duplicate output image filename '{file_name}'")]
    DuplicateOutputName { file_name: String },
    /// Invalid `[weather]` configuration.
    #[error("invalid [weather] configuration in {scope}: {reason}")]
    InvalidWeather { scope: String, reason: String },
    /// Invalid `[[entity]]` configuration.
    #[error("invalid [[entity]] in {scope}: {reason}")]
    InvalidEntity { scope: String, reason: String },
    /// Too many `[[entity]]` entries in one shot or top-level scope.
    #[error("too many {kind} entities in {scope} ({count}; max {max})")]
    TooManyEntities {
        scope: String,
        kind: &'static str,
        count: usize,
        max: usize,
    },
    /// Too many `kind = "effect"` entries scheduled within a single 1-second window.
    #[error(
        "too many effects in {scope} within 1000ms window starting at {window_start_ms}ms ({count}; max {max}/s)"
    )]
    EffectRateExceeded {
        scope: String,
        window_start_ms: u64,
        count: usize,
        max: usize,
    },
    /// Invalid `[state]` or `[shot.state]` configuration.
    #[error("invalid [state] configuration in {scope}: {reason}")]
    InvalidState { scope: String, reason: String },
}

/// Visual quality preset selectable in a scene file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScenePreset {
    /// Enhanced `ET Gold` renderer preset.
    EtGold,
    /// Faithful classic W:ET renderer preset.
    Classic,
}

impl ScenePreset {
    /// Parses a scene `preset` string (case-insensitive).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "etgold" | "et_gold" | "et-gold" => Some(Self::EtGold),
            "classic" => Some(Self::Classic),
            _ => None,
        }
    }

    /// Canonical lowercase preset string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::EtGold => "etgold",
            Self::Classic => "classic",
        }
    }
}

/// Typed TOML cvar value accepted in `cvars` tables (string, int, float, or bool).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum SceneCvarValue {
    /// Boolean (`true` -> `"1"`, `false` -> `"0"`).
    Bool(bool),
    /// 64-bit signed integer.
    Int(i64),
    /// Finite floating-point value.
    Float(f64),
    /// Raw string value.
    String(String),
}

impl SceneCvarValue {
    /// Validates and formats this value as a Quake/ET cvar string.
    pub fn to_cvar_string(&self, scope: &str, name: &str) -> Result<String, ScenePlanError> {
        match self {
            Self::Bool(b) => Ok(if *b { "1" } else { "0" }.to_owned()),
            Self::Int(i) => Ok(i.to_string()),
            Self::Float(f) => {
                if !f.is_finite() {
                    return Err(ScenePlanError::InvalidCvarValue {
                        scope: scope.to_owned(),
                        name: name.to_owned(),
                        reason: "non-finite float".to_owned(),
                    });
                }
                let normalized = if *f == 0.0 { 0.0 } else { *f };
                Ok(normalized.to_string())
            }
            Self::String(s) => {
                if s.len() > MAX_CVAR_VALUE_LEN {
                    return Err(ScenePlanError::InvalidCvarValue {
                        scope: scope.to_owned(),
                        name: name.to_owned(),
                        reason: format!("exceeds {MAX_CVAR_VALUE_LEN} bytes"),
                    });
                }
                if s.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r') {
                    return Err(ScenePlanError::InvalidCvarValue {
                        scope: scope.to_owned(),
                        name: name.to_owned(),
                        reason: "contains NUL or newline".to_owned(),
                    });
                }
                Ok(s.clone())
            }
        }
    }
}

/// Per-shot readiness / settle requirements.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SceneSettle {
    /// Minimum rendered frames after map load / pose+cvar switch before capture.
    pub frames: u32,
    /// Minimum real seconds elapsed after ready before capture.
    pub delay_secs: f64,
}

impl Default for SceneSettle {
    fn default() -> Self {
        Self {
            frames: DEFAULT_SETTLE_FRAMES,
            delay_secs: 0.0,
        }
    }
}

/// Deterministic presentation clock mode configured by `[time]` or CLI capture flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SceneTimeMode {
    /// Normal live clock (no deterministic time override).
    #[default]
    Live,
    /// Frozen at a single timestamp `ms` (`dt = 0` on every frame).
    Frozen {
        /// Constant presentation timestamp in milliseconds.
        ms: u64,
    },
    /// Fixed-step frame series starting at `start_ms` and advancing by `step_ms` per frame.
    FixedStep {
        /// Initial presentation timestamp in milliseconds.
        start_ms: u64,
        /// Per-frame presentation increment in milliseconds.
        step_ms: u32,
    },
}

/// Validated `[time]` configuration parsed from a `--scene` file or CLI capture flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SceneTime {
    /// Presentation clock mode (`Live`, `Frozen`, or `FixedStep`).
    pub mode: SceneTimeMode,
    /// Optional deterministic root seed for particles and procedural VFX PRNGs.
    pub seed: Option<u64>,
}

impl SceneTime {
    /// Returns `true` when neither a deterministic clock mode nor an explicit seed is active.
    #[must_use]
    pub const fn is_live_unseeded(self) -> bool {
        matches!(self.mode, SceneTimeMode::Live) && self.seed.is_none()
    }

    /// Returns `true` when the presentation clock is driven deterministically (`Frozen` or
    /// `FixedStep`).
    #[must_use]
    pub const fn is_deterministic(self) -> bool {
        !matches!(self.mode, SceneTimeMode::Live)
    }

    /// Canonical mode string recorded in `manifest.json`.
    #[must_use]
    pub const fn mode_str(self) -> &'static str {
        match self.mode {
            SceneTimeMode::Live => "live",
            SceneTimeMode::Frozen { .. } => "frozen",
            SceneTimeMode::FixedStep { .. } => "fixed_step",
        }
    }
}

/// One validated `[[shot]]` definition (in original scene file order).
#[derive(Debug, Clone, PartialEq)]
pub struct SceneShot {
    /// Safe shot identifier used in output filenames (`<name>.png` or `<name>_<variant>.png`).
    pub name: String,
    /// Normalized lowercase BSP map name.
    pub map: String,
    /// Camera eye position in ET Z-up coordinates.
    pub pos: Vec3,
    /// Resolved look-at target in ET Z-up coordinates (`None` = default `+X` slightly down).
    pub look: Option<Vec3>,
    /// Explicit ET `[pitch, yaw, roll]` angles in degrees when specified via `angles`.
    pub angles: Option<Vec3>,
    /// Optional horizontal 4:3 FOV in degrees (`cg_fov` convention).
    pub fov: Option<f32>,
    /// Per-shot cvar overrides (layered on top of top-level `cvars`).
    pub cvars: BTreeMap<String, String>,
    /// Optional per-variant cvar overrides (each produces one image from the same pose).
    pub variants: BTreeMap<String, BTreeMap<String, String>>,
    /// Optional per-shot `[shot.weather]` override.
    pub weather: Option<SceneWeather>,
    /// Optional per-shot `[[shot.entity]]` synthetic entities appended to top-level entities.
    pub entities: Vec<SceneEntity>,
    /// Optional per-shot `[shot.state]` event/scenario/brush overrides.
    pub state: Option<super::state::SceneEventState>,
}

/// One expanded concrete image render item (`shot` or `shot × variant`).
#[derive(Debug, Clone, PartialEq)]
pub struct SceneRenderItem {
    /// Index of the owning shot in [`ScenePlan::shots`].
    pub shot_index: usize,
    /// Shot name.
    pub shot_name: String,
    /// Variant name, or `None` when the shot has no variants.
    pub variant_name: Option<String>,
    /// Normalized lowercase BSP map name.
    pub map: String,
    /// Camera eye position in ET Z-up coordinates.
    pub pos: Vec3,
    /// Resolved camera look-at target in ET Z-up coordinates.
    pub look: Option<Vec3>,
    /// Explicit ET `[pitch, yaw, roll]` angles in degrees when `angles` was provided.
    pub angles: Option<Vec3>,
    /// Optional horizontal 4:3 FOV in degrees.
    pub fov: Option<f32>,
    /// Per-shot + per-variant cvar overrides (variant overrides shot; excludes top-level `cvars`).
    pub overrides: BTreeMap<String, String>,
    /// Complete effective cvar map (top-level + shot + variant) recorded into `manifest.json`.
    pub effective_cvars: BTreeMap<String, String>,
    /// Effective `[weather]` override for this render (`shot.weather` overrides top-level).
    pub weather: Option<SceneWeather>,
    /// Complete effective synthetic entity list for this render (top-level + per-shot).
    pub entities: Vec<SceneEntity>,
    /// Complete effective map event / scenario / brush state for this render.
    pub state: super::state::SceneEventState,
    /// Output PNG filename (`<shot>.png` or `<shot>_<variant>.png`).
    pub file_name: String,
}

/// Validated, typed batch scene plan ready for execution.
#[derive(Debug, Clone, PartialEq)]
pub struct ScenePlan {
    /// Optional top-level default map name.
    pub default_map: Option<String>,
    /// Optional visual preset override.
    pub preset: Option<ScenePreset>,
    /// Optional window width override.
    pub width: Option<u32>,
    /// Optional window height override.
    pub height: Option<u32>,
    /// Optional output directory (overridable by `--scene-out`).
    pub out: Option<PathBuf>,
    /// Top-level cvars applied once before loading the first map.
    pub cvars: BTreeMap<String, String>,
    /// Settle gating parameters shared across all renders.
    pub settle: SceneSettle,
    /// Deterministic presentation clock and VFX seed settings (`[time]`).
    pub time: SceneTime,
    /// Optional top-level `[weather]` override.
    pub weather: Option<SceneWeather>,
    /// Top-level `[[entity]]` synthetic entities shared across shots.
    pub entities: Vec<SceneEntity>,
    /// Top-level `[state]` event/scenario/brush defaults shared across shots.
    pub state: super::state::SceneEventState,
    /// Validated shots in file order.
    pub shots: Vec<SceneShot>,
    /// Expanded render queue grouped by map (preserving first-seen map order).
    pub render_queue: Vec<SceneRenderItem>,
    /// Distinct map names in execution order.
    pub map_order: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawSceneFile {
    pub(super) map: Option<String>,
    pub(super) preset: Option<String>,
    pub(super) width: Option<u32>,
    pub(super) height: Option<u32>,
    pub(super) out: Option<String>,
    #[serde(default)]
    pub(super) cvars: BTreeMap<String, SceneCvarValue>,
    #[serde(default)]
    pub(super) settle: Option<RawSettle>,
    #[serde(default)]
    pub(super) time: Option<RawTime>,
    #[serde(default)]
    pub(super) weather: Option<RawWeather>,
    #[serde(default)]
    pub(super) entity: Vec<RawSceneEntity>,
    #[serde(default)]
    pub(super) state: Option<super::state::RawSceneState>,
    #[serde(default)]
    pub(super) shot: Vec<RawShot>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawSettle {
    pub(super) frames: Option<u32>,
    pub(super) delay_secs: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawTime {
    pub(super) frozen_ms: Option<u64>,
    pub(super) fixed_step_ms: Option<u32>,
    pub(super) start_ms: Option<u64>,
    pub(super) seed: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawWeather {
    pub(super) kind: String,
    pub(super) intensity: Option<f32>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum RawAnimRef {
    Int(i64),
    Str(String),
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub(super) enum RawSceneEntity {
    Player(RawScenePlayer),
    Model(RawSceneModel),
    Effect(RawSceneEffect),
    Dlight(RawSceneDlight),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawScenePlayer {
    pub(super) team: Option<String>,
    pub(super) class: Option<String>,
    pub(super) weapon: Option<String>,
    pub(super) pos: [f32; 3],
    pub(super) angles: Option<[f32; 3]>,
    pub(super) legs: Option<RawAnimRef>,
    pub(super) torso: Option<RawAnimRef>,
    #[serde(default)]
    pub(super) firing: bool,
    #[serde(default)]
    pub(super) rank: u8,
    #[serde(default)]
    pub(super) crouch: bool,
    #[serde(default)]
    pub(super) prone: bool,
    #[serde(default)]
    pub(super) dead: bool,
    pub(super) name: Option<String>,
    pub(super) character: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawSceneModel {
    pub(super) model: String,
    pub(super) pos: [f32; 3],
    pub(super) angles: Option<[f32; 3]>,
    pub(super) scale: Option<f32>,
    pub(super) skin: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawSceneEffect {
    #[serde(alias = "name")]
    pub(super) etgfx: String,
    pub(super) pos: [f32; 3],
    pub(super) at_ms: Option<u64>,
    pub(super) dir: Option<[f32; 3]>,
    pub(super) scale: Option<f32>,
    pub(super) radius: Option<f32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawSceneDlight {
    pub(super) pos: [f32; 3],
    pub(super) color: [f32; 3],
    pub(super) radius: f32,
    pub(super) intensity: Option<f32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawShot {
    pub(super) name: String,
    pub(super) map: Option<String>,
    pub(super) pos: [f32; 3],
    pub(super) look: Option<[f32; 3]>,
    pub(super) angles: Option<[f32; 3]>,
    pub(super) fov: Option<f32>,
    #[serde(default)]
    pub(super) cvars: BTreeMap<String, SceneCvarValue>,
    #[serde(default)]
    pub(super) variants: BTreeMap<String, BTreeMap<String, SceneCvarValue>>,
    #[serde(default)]
    pub(super) weather: Option<RawWeather>,
    #[serde(default)]
    pub(super) entity: Vec<RawSceneEntity>,
    #[serde(default)]
    pub(super) state: Option<super::state::RawSceneState>,
}

const _: usize = MAX_SCENE_ENTITIES;
const _: usize = MAX_SCENE_PLAYERS;
const _: usize = MAX_SCENE_MODELS;
const _: usize = MAX_SCENE_EFFECTS;
const _: usize = MAX_SCENE_DLIGHTS;
const _: usize = MAX_SCENE_EFFECTS_PER_SEC;
