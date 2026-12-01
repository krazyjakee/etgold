//! Bevy-free parser, validator, manifest formatter, and `scene_shot` snippet builder for
//! `--scene <file.toml>` batch rendering (#41).
//!
//! All spatial coordinates (`pos`, `look`, `angles`) remain strictly in **id Tech 3 Z-up**
//! space (`+X` East, `+Y` North, `+Z` Up). Scene files are treated as untrusted input: byte
//! size, shot/variant/cvar counts, resolution bounds, identifiers, and numeric finiteness are
//! validated with hard caps before any renderer or filesystem action runs.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use glam::Vec3;
use serde::Deserialize;
use thiserror::Error;

use crate::classes::{NUM_RANKS, PlayerClass, Team};
use crate::scene_entities::{
    MAX_DLIGHT_INTENSITY, MAX_DLIGHT_RADIUS, MAX_EFFECT_RADIUS, MAX_EFFECT_SCALE,
    MAX_ENTITY_PATH_LEN, MAX_MODEL_SCALE, MAX_SCENE_DLIGHTS, MAX_SCENE_EFFECTS,
    MAX_SCENE_EFFECTS_PER_SEC, MAX_SCENE_ENTITIES, MAX_SCENE_MODELS, MAX_SCENE_PLAYERS,
    MAX_WEATHER_INTENSITY, MIN_DLIGHT_INTENSITY, MIN_DLIGHT_RADIUS, MIN_EFFECT_RADIUS,
    MIN_EFFECT_SCALE, MIN_MODEL_SCALE, SceneAnimRef, SceneDlightEntity, SceneEffectEntity,
    SceneEntity, SceneModelEntity, ScenePlayerEntity, SceneWeather, SceneWeatherKind,
    default_weapon_for, parse_scene_class, parse_scene_team, parse_scene_weapon,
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

/// Filesystem cvars that an untrusted scene file is forbidden from overriding (guards isolated
/// `fs_homepath` and mounted base/mod paths).
const FORBIDDEN_SCENE_CVARS: &[&str] = &[
    "fs_homepath",
    "fs_basepath",
    "fs_game",
    "fs_basegame",
    "fs_cdpath",
];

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
    /// Invalid `[weather]` configuration (#43).
    #[error("invalid [weather] configuration in {scope}: {reason}")]
    InvalidWeather { scope: String, reason: String },
    /// Invalid `[[entity]]` configuration (#43).
    #[error("invalid [[entity]] in {scope}: {reason}")]
    InvalidEntity { scope: String, reason: String },
    /// Too many `[[entity]]` entries in one shot or top-level scope (#43).
    #[error("too many {kind} entities in {scope} ({count}; max {max})")]
    TooManyEntities {
        scope: String,
        kind: &'static str,
        count: usize,
        max: usize,
    },
    /// Too many `kind = "effect"` entries scheduled within a single 1-second window (#43).
    #[error(
        "too many effects in {scope} within 1000ms window starting at {window_start_ms}ms ({count}; max {max}/s)"
    )]
    EffectRateExceeded {
        scope: String,
        window_start_ms: u64,
        count: usize,
        max: usize,
    },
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

/// Deterministic presentation clock mode configured by `[time]` or CLI capture flags (#42).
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

/// Validated `[time]` configuration parsed from a `--scene` file or CLI capture flags (#42).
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
    /// Optional per-shot `[shot.weather]` override (#43).
    pub weather: Option<SceneWeather>,
    /// Optional per-shot `[[shot.entity]]` synthetic entities appended to top-level entities (#43).
    pub entities: Vec<SceneEntity>,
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
    /// Effective `[weather]` override for this render (`shot.weather` overrides top-level, #43).
    pub weather: Option<SceneWeather>,
    /// Complete effective synthetic entity list for this render (top-level + per-shot, #43).
    pub entities: Vec<SceneEntity>,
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
    /// Deterministic presentation clock and VFX seed settings (`[time]`, #42).
    pub time: SceneTime,
    /// Optional top-level `[weather]` override (#43).
    pub weather: Option<SceneWeather>,
    /// Top-level `[[entity]]` synthetic entities shared across shots (#43).
    pub entities: Vec<SceneEntity>,
    /// Validated shots in file order.
    pub shots: Vec<SceneShot>,
    /// Expanded render queue grouped by map (preserving first-seen map order).
    pub render_queue: Vec<SceneRenderItem>,
    /// Distinct map names in execution order.
    pub map_order: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSceneFile {
    map: Option<String>,
    preset: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    out: Option<String>,
    #[serde(default)]
    cvars: BTreeMap<String, SceneCvarValue>,
    #[serde(default)]
    settle: Option<RawSettle>,
    #[serde(default)]
    time: Option<RawTime>,
    #[serde(default)]
    weather: Option<RawWeather>,
    #[serde(default)]
    entity: Vec<RawSceneEntity>,
    #[serde(default)]
    shot: Vec<RawShot>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSettle {
    frames: Option<u32>,
    delay_secs: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTime {
    frozen_ms: Option<u64>,
    fixed_step_ms: Option<u32>,
    start_ms: Option<u64>,
    seed: Option<u64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWeather {
    kind: String,
    intensity: Option<f32>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawAnimRef {
    Int(i64),
    Str(String),
}

#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
enum RawSceneEntity {
    Player(RawScenePlayer),
    Model(RawSceneModel),
    Effect(RawSceneEffect),
    Dlight(RawSceneDlight),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawScenePlayer {
    team: Option<String>,
    class: Option<String>,
    weapon: Option<String>,
    pos: [f32; 3],
    angles: Option<[f32; 3]>,
    legs: Option<RawAnimRef>,
    torso: Option<RawAnimRef>,
    #[serde(default)]
    firing: bool,
    #[serde(default)]
    rank: u8,
    #[serde(default)]
    crouch: bool,
    #[serde(default)]
    prone: bool,
    #[serde(default)]
    dead: bool,
    name: Option<String>,
    character: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSceneModel {
    model: String,
    pos: [f32; 3],
    angles: Option<[f32; 3]>,
    scale: Option<f32>,
    skin: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSceneEffect {
    #[serde(alias = "name")]
    etgfx: String,
    pos: [f32; 3],
    at_ms: Option<u64>,
    dir: Option<[f32; 3]>,
    scale: Option<f32>,
    radius: Option<f32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawSceneDlight {
    pos: [f32; 3],
    color: [f32; 3],
    radius: f32,
    intensity: Option<f32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawShot {
    name: String,
    map: Option<String>,
    pos: [f32; 3],
    look: Option<[f32; 3]>,
    angles: Option<[f32; 3]>,
    fov: Option<f32>,
    #[serde(default)]
    cvars: BTreeMap<String, SceneCvarValue>,
    #[serde(default)]
    variants: BTreeMap<String, BTreeMap<String, SceneCvarValue>>,
    #[serde(default)]
    weather: Option<RawWeather>,
    #[serde(default)]
    entity: Vec<RawSceneEntity>,
}

/// Returns `true` when `raw` is a safe shot, variant, or map identifier with no path traversal.
#[must_use]
pub fn is_valid_scene_ident(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > MAX_IDENT_LEN {
        return false;
    }
    if raw.starts_with('.') || raw.ends_with('.') || raw.contains("..") {
        return false;
    }
    raw.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn is_valid_cvar_name(name: &str) -> bool {
    if name.is_empty() || name.len() > MAX_CVAR_NAME_LEN {
        return false;
    }
    name.bytes()
        .all(|b| b.is_ascii_graphic() && !matches!(b, b'\\' | b'"' | b';'))
}

fn is_forbidden_scene_cvar(name: &str) -> bool {
    FORBIDDEN_SCENE_CVARS
        .iter()
        .any(|forbidden| forbidden.eq_ignore_ascii_case(name))
}

fn validate_cvars(
    raw: &BTreeMap<String, SceneCvarValue>,
    scope: &str,
) -> Result<BTreeMap<String, String>, ScenePlanError> {
    if raw.len() > MAX_CVARS_PER_SCOPE {
        return Err(ScenePlanError::TooManyCvars {
            scope: scope.to_owned(),
            count: raw.len(),
            max: MAX_CVARS_PER_SCOPE,
        });
    }
    let mut out = BTreeMap::new();
    for (name, val) in raw {
        if !is_valid_cvar_name(name) {
            return Err(ScenePlanError::InvalidCvarName {
                scope: scope.to_owned(),
                name: name.clone(),
            });
        }
        if is_forbidden_scene_cvar(name) {
            return Err(ScenePlanError::ForbiddenCvar {
                scope: scope.to_owned(),
                name: name.clone(),
            });
        }
        let formatted = val.to_cvar_string(scope, name)?;
        out.insert(name.clone(), formatted);
    }
    Ok(out)
}

fn validate_time(raw: RawTime) -> Result<SceneTime, ScenePlanError> {
    if raw.frozen_ms.is_some() && raw.fixed_step_ms.is_some() {
        return Err(ScenePlanError::InvalidTime(
            "frozen_ms and fixed_step_ms are mutually exclusive (choose one)".to_owned(),
        ));
    }
    if raw.frozen_ms.is_some() && raw.start_ms.is_some() {
        return Err(ScenePlanError::InvalidTime(
            "start_ms cannot be combined with frozen_ms (use start_ms with fixed_step_ms)"
                .to_owned(),
        ));
    }
    if raw.start_ms.is_some() && raw.fixed_step_ms.is_none() {
        return Err(ScenePlanError::InvalidTime(
            "start_ms requires fixed_step_ms".to_owned(),
        ));
    }
    let mode = if let Some(ms) = raw.frozen_ms {
        if ms > MAX_SCENE_TIME_MS {
            return Err(ScenePlanError::InvalidTime(format!(
                "frozen_ms must be <= {MAX_SCENE_TIME_MS} (got {ms})"
            )));
        }
        SceneTimeMode::Frozen { ms }
    } else if let Some(step_ms) = raw.fixed_step_ms {
        if !(MIN_FIXED_STEP_MS..=MAX_FIXED_STEP_MS).contains(&step_ms) {
            return Err(ScenePlanError::InvalidTime(format!(
                "fixed_step_ms must be {MIN_FIXED_STEP_MS}..={MAX_FIXED_STEP_MS} (got {step_ms})"
            )));
        }
        let start_ms = raw.start_ms.unwrap_or(0);
        if start_ms > MAX_SCENE_TIME_MS {
            return Err(ScenePlanError::InvalidTime(format!(
                "start_ms must be <= {MAX_SCENE_TIME_MS} (got {start_ms})"
            )));
        }
        SceneTimeMode::FixedStep { start_ms, step_ms }
    } else {
        SceneTimeMode::Live
    };
    Ok(SceneTime {
        mode,
        seed: raw.seed,
    })
}

fn validate_out_path(raw: &str) -> Result<PathBuf, ScenePlanError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 512
        || trimmed.bytes().any(|b| b == 0 || b == b'\n' || b == b'\r')
    {
        return Err(ScenePlanError::InvalidOutPath(raw.to_owned()));
    }
    let path = PathBuf::from(trimmed);
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(ScenePlanError::InvalidOutPath(raw.to_owned()));
    }
    Ok(path)
}

fn validate_vec3(v: [f32; 3], shot: &str, field: &'static str) -> Result<Vec3, ScenePlanError> {
    let vec = Vec3::from_array(v);
    if !vec.is_finite() {
        return Err(ScenePlanError::InvalidVector {
            shot: shot.to_owned(),
            field,
        });
    }
    Ok(vec)
}

fn validate_weather(raw: RawWeather, scope: &str) -> Result<SceneWeather, ScenePlanError> {
    let Some(kind) = SceneWeatherKind::parse(&raw.kind) else {
        return Err(ScenePlanError::InvalidWeather {
            scope: scope.to_owned(),
            reason: format!(
                "unknown kind '{}' (expected 'rain', 'snow', or 'none')",
                raw.kind
            ),
        });
    };
    let intensity = match raw.intensity {
        Some(v) => {
            if !v.is_finite() || !(0.0..=MAX_WEATHER_INTENSITY).contains(&v) {
                return Err(ScenePlanError::InvalidWeather {
                    scope: scope.to_owned(),
                    reason: format!(
                        "intensity must be finite in 0.0..={MAX_WEATHER_INTENSITY} (got {v})"
                    ),
                });
            }
            if matches!(kind, SceneWeatherKind::None) {
                0.0
            } else {
                v
            }
        }
        None => {
            if matches!(kind, SceneWeatherKind::None) {
                0.0
            } else {
                1.0
            }
        }
    };
    Ok(SceneWeather { kind, intensity })
}

fn validate_entity_vec3(
    v: [f32; 3],
    scope: &str,
    field: &'static str,
) -> Result<Vec3, ScenePlanError> {
    let vec = Vec3::from_array(v);
    if !vec.is_finite() {
        return Err(ScenePlanError::InvalidEntity {
            scope: scope.to_owned(),
            reason: format!("'{field}' contains non-finite coordinates"),
        });
    }
    Ok(vec)
}

fn validate_vfs_asset_path(
    raw: &str,
    scope: &str,
    field: &'static str,
) -> Result<String, ScenePlanError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_ENTITY_PATH_LEN {
        return Err(ScenePlanError::InvalidEntity {
            scope: scope.to_owned(),
            reason: format!(
                "'{field}' must be 1..={MAX_ENTITY_PATH_LEN} bytes (got {} bytes)",
                trimmed.len()
            ),
        });
    }
    if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(ScenePlanError::InvalidEntity {
            scope: scope.to_owned(),
            reason: format!("'{field}' contains control characters"),
        });
    }
    let normalized = trimmed.replace('\\', "/");
    if normalized.starts_with('/')
        || normalized.contains(':')
        || normalized.split('/').any(|seg| seg == "..")
    {
        return Err(ScenePlanError::InvalidEntity {
            scope: scope.to_owned(),
            reason: format!("'{field}' must be a relative VFS path without '..' (got '{raw}')"),
        });
    }
    Ok(normalized)
}

fn validate_anim_ref(
    raw: RawAnimRef,
    scope: &str,
    field: &'static str,
) -> Result<SceneAnimRef, ScenePlanError> {
    match raw {
        RawAnimRef::Int(idx) => {
            if !(0..512).contains(&idx) {
                return Err(ScenePlanError::InvalidEntity {
                    scope: scope.to_owned(),
                    reason: format!("'{field}' animation index must be 0..512 (got {idx})"),
                });
            }
            Ok(SceneAnimRef::Index(idx as u16))
        }
        RawAnimRef::Str(name) => {
            let trimmed = name.trim();
            if trimmed.is_empty() || trimmed.len() > MAX_ENTITY_PATH_LEN {
                return Err(ScenePlanError::InvalidEntity {
                    scope: scope.to_owned(),
                    reason: format!(
                        "'{field}' animation name must be 1..={MAX_ENTITY_PATH_LEN} bytes"
                    ),
                });
            }
            if trimmed.bytes().any(|b| b < 0x20 || b == 0x7f) {
                return Err(ScenePlanError::InvalidEntity {
                    scope: scope.to_owned(),
                    reason: format!("'{field}' animation name contains control characters"),
                });
            }
            Ok(SceneAnimRef::Name(trimmed.to_owned()))
        }
    }
}

fn validate_entity(raw: RawSceneEntity, scope: &str) -> Result<SceneEntity, ScenePlanError> {
    match raw {
        RawSceneEntity::Player(p) => {
            let team = match p.team {
                Some(ref raw_team) => {
                    parse_scene_team(raw_team).ok_or_else(|| ScenePlanError::InvalidEntity {
                        scope: scope.to_owned(),
                        reason: format!(
                            "unknown player team '{raw_team}' (expected 'axis', 'allies', or 'spectator')"
                        ),
                    })?
                }
                None => Team::Allies,
            };
            let class = match p.class {
                Some(ref raw_class) => {
                    parse_scene_class(raw_class).ok_or_else(|| ScenePlanError::InvalidEntity {
                        scope: scope.to_owned(),
                        reason: format!(
                            "unknown player class '{raw_class}' (expected 'soldier', 'medic', 'engineer', 'fieldops', or 'covertops')"
                        ),
                    })?
                }
                None => PlayerClass::Soldier,
            };
            let weapon = match p.weapon {
                Some(ref raw_weap) => {
                    parse_scene_weapon(raw_weap).ok_or_else(|| ScenePlanError::InvalidEntity {
                        scope: scope.to_owned(),
                        reason: format!("unknown player weapon '{raw_weap}'"),
                    })?
                }
                None => default_weapon_for(team, class),
            };
            let pos = validate_entity_vec3(p.pos, scope, "pos")?;
            let angles = match p.angles {
                Some(a) => validate_entity_vec3(a, scope, "angles")?,
                None => Vec3::ZERO,
            };
            let legs = match p.legs {
                Some(r) => Some(validate_anim_ref(r, scope, "legs")?),
                None => None,
            };
            let torso = match p.torso {
                Some(r) => Some(validate_anim_ref(r, scope, "torso")?),
                None => None,
            };
            if p.crouch && p.prone {
                return Err(ScenePlanError::InvalidEntity {
                    scope: scope.to_owned(),
                    reason: "player cannot have both 'crouch = true' and 'prone = true'".to_owned(),
                });
            }
            if usize::from(p.rank) >= NUM_RANKS {
                return Err(ScenePlanError::InvalidEntity {
                    scope: scope.to_owned(),
                    reason: format!("player rank must be 0..={} (got {})", NUM_RANKS - 1, p.rank),
                });
            }
            let name = match p.name {
                Some(ref raw_name) => {
                    let trimmed = raw_name.trim();
                    if trimmed.is_empty() || trimmed.len() > MAX_ENTITY_PATH_LEN {
                        return Err(ScenePlanError::InvalidEntity {
                            scope: scope.to_owned(),
                            reason: format!(
                                "player 'name' must be 1..={MAX_ENTITY_PATH_LEN} bytes"
                            ),
                        });
                    }
                    if trimmed
                        .bytes()
                        .any(|b| b < 0x20 || b == 0x7f || b == b'\\' || b == b'"' || b == b';')
                    {
                        return Err(ScenePlanError::InvalidEntity {
                            scope: scope.to_owned(),
                            reason: "player 'name' contains disallowed characters \
                                     (control chars, '\\', '\"', or ';')"
                                .to_owned(),
                        });
                    }
                    Some(trimmed.to_owned())
                }
                None => None,
            };
            let character = match p.character {
                Some(ref c) => Some(validate_vfs_asset_path(c, scope, "character")?),
                None => None,
            };
            Ok(SceneEntity::Player(ScenePlayerEntity {
                team,
                class,
                weapon,
                pos,
                angles,
                legs,
                torso,
                firing: p.firing,
                rank: p.rank,
                crouch: p.crouch,
                prone: p.prone,
                dead: p.dead,
                name,
                character,
            }))
        }
        RawSceneEntity::Model(m) => {
            let model = validate_vfs_asset_path(&m.model, scope, "model")?;
            let pos = validate_entity_vec3(m.pos, scope, "pos")?;
            let angles = match m.angles {
                Some(a) => validate_entity_vec3(a, scope, "angles")?,
                None => Vec3::ZERO,
            };
            let scale = match m.scale {
                Some(s) => {
                    if !s.is_finite() || !(MIN_MODEL_SCALE..=MAX_MODEL_SCALE).contains(&s) {
                        return Err(ScenePlanError::InvalidEntity {
                            scope: scope.to_owned(),
                            reason: format!(
                                "model 'scale' must be finite in {MIN_MODEL_SCALE}..={MAX_MODEL_SCALE} (got {s})"
                            ),
                        });
                    }
                    s
                }
                None => 1.0,
            };
            let skin = match m.skin {
                Some(ref s) => Some(validate_vfs_asset_path(s, scope, "skin")?),
                None => None,
            };
            Ok(SceneEntity::Model(SceneModelEntity {
                model,
                pos,
                angles,
                scale,
                skin,
            }))
        }
        RawSceneEntity::Effect(e) => {
            let etgfx = validate_vfs_asset_path(&e.etgfx, scope, "etgfx")?;
            let pos = validate_entity_vec3(e.pos, scope, "pos")?;
            let at_ms = e.at_ms.unwrap_or(0);
            if at_ms > MAX_SCENE_TIME_MS {
                return Err(ScenePlanError::InvalidEntity {
                    scope: scope.to_owned(),
                    reason: format!("effect 'at_ms' must be <= {MAX_SCENE_TIME_MS} (got {at_ms})"),
                });
            }
            let dir = match e.dir {
                Some(d) => {
                    let v = validate_entity_vec3(d, scope, "dir")?;
                    v.try_normalize()
                        .ok_or_else(|| ScenePlanError::InvalidEntity {
                            scope: scope.to_owned(),
                            reason: "effect 'dir' must be non-zero".to_owned(),
                        })?
                }
                None => Vec3::Z,
            };
            let scale = match e.scale {
                Some(s) => {
                    if !s.is_finite() || !(MIN_EFFECT_SCALE..=MAX_EFFECT_SCALE).contains(&s) {
                        return Err(ScenePlanError::InvalidEntity {
                            scope: scope.to_owned(),
                            reason: format!(
                                "effect 'scale' must be finite in {MIN_EFFECT_SCALE}..={MAX_EFFECT_SCALE} (got {s})"
                            ),
                        });
                    }
                    s
                }
                None => 1.0,
            };
            let radius = match e.radius {
                Some(r) => {
                    if !r.is_finite() || !(MIN_EFFECT_RADIUS..=MAX_EFFECT_RADIUS).contains(&r) {
                        return Err(ScenePlanError::InvalidEntity {
                            scope: scope.to_owned(),
                            reason: format!(
                                "effect 'radius' must be finite in {MIN_EFFECT_RADIUS}..={MAX_EFFECT_RADIUS} (got {r})"
                            ),
                        });
                    }
                    Some(r)
                }
                None => None,
            };
            Ok(SceneEntity::Effect(SceneEffectEntity {
                etgfx,
                pos,
                at_ms,
                dir,
                scale,
                radius,
            }))
        }
        RawSceneEntity::Dlight(d) => {
            let pos = validate_entity_vec3(d.pos, scope, "pos")?;
            if !d.color.iter().all(|c| c.is_finite()) {
                return Err(ScenePlanError::InvalidEntity {
                    scope: scope.to_owned(),
                    reason: "dlight 'color' contains non-finite channels".to_owned(),
                });
            }
            let color = [
                d.color[0].clamp(0.0, 1.0),
                d.color[1].clamp(0.0, 1.0),
                d.color[2].clamp(0.0, 1.0),
            ];
            if !d.radius.is_finite() || !(MIN_DLIGHT_RADIUS..=MAX_DLIGHT_RADIUS).contains(&d.radius)
            {
                return Err(ScenePlanError::InvalidEntity {
                    scope: scope.to_owned(),
                    reason: format!(
                        "dlight 'radius' must be finite in {MIN_DLIGHT_RADIUS}..={MAX_DLIGHT_RADIUS} (got {})",
                        d.radius
                    ),
                });
            }
            let intensity = match d.intensity {
                Some(i) => {
                    if !i.is_finite() || !(MIN_DLIGHT_INTENSITY..=MAX_DLIGHT_INTENSITY).contains(&i)
                    {
                        return Err(ScenePlanError::InvalidEntity {
                            scope: scope.to_owned(),
                            reason: format!(
                                "dlight 'intensity' must be finite in {MIN_DLIGHT_INTENSITY}..={MAX_DLIGHT_INTENSITY} (got {i})"
                            ),
                        });
                    }
                    i
                }
                None => 1.0,
            };
            Ok(SceneEntity::Dlight(SceneDlightEntity {
                pos,
                color,
                radius: d.radius,
                intensity,
            }))
        }
    }
}

fn validate_entity_caps(entities: &[SceneEntity], scope: &str) -> Result<(), ScenePlanError> {
    if entities.len() > MAX_SCENE_ENTITIES {
        return Err(ScenePlanError::TooManyEntities {
            scope: scope.to_owned(),
            kind: "total",
            count: entities.len(),
            max: MAX_SCENE_ENTITIES,
        });
    }
    let mut players = 0usize;
    let mut models = 0usize;
    let mut effects = 0usize;
    let mut dlights = 0usize;
    let mut effect_times = Vec::new();
    for entity in entities {
        match entity {
            SceneEntity::Player(_) => players += 1,
            SceneEntity::Model(_) => models += 1,
            SceneEntity::Effect(e) => {
                effects += 1;
                effect_times.push(e.at_ms);
            }
            SceneEntity::Dlight(_) => dlights += 1,
        }
    }
    if players > MAX_SCENE_PLAYERS {
        return Err(ScenePlanError::TooManyEntities {
            scope: scope.to_owned(),
            kind: "player",
            count: players,
            max: MAX_SCENE_PLAYERS,
        });
    }
    if models > MAX_SCENE_MODELS {
        return Err(ScenePlanError::TooManyEntities {
            scope: scope.to_owned(),
            kind: "model",
            count: models,
            max: MAX_SCENE_MODELS,
        });
    }
    if effects > MAX_SCENE_EFFECTS {
        return Err(ScenePlanError::TooManyEntities {
            scope: scope.to_owned(),
            kind: "effect",
            count: effects,
            max: MAX_SCENE_EFFECTS,
        });
    }
    if dlights > MAX_SCENE_DLIGHTS {
        return Err(ScenePlanError::TooManyEntities {
            scope: scope.to_owned(),
            kind: "dlight",
            count: dlights,
            max: MAX_SCENE_DLIGHTS,
        });
    }
    effect_times.sort_unstable();
    let mut left = 0usize;
    for (right, &time_ms) in effect_times.iter().enumerate() {
        while time_ms.saturating_sub(effect_times[left]) >= 1_000 {
            left += 1;
        }
        let count = right - left + 1;
        if count > MAX_SCENE_EFFECTS_PER_SEC {
            return Err(ScenePlanError::EffectRateExceeded {
                scope: scope.to_owned(),
                window_start_ms: effect_times[left],
                count,
                max: MAX_SCENE_EFFECTS_PER_SEC,
            });
        }
    }
    Ok(())
}

fn validate_entities(
    raw: Vec<RawSceneEntity>,
    scope: &str,
) -> Result<Vec<SceneEntity>, ScenePlanError> {
    if raw.len() > MAX_SCENE_ENTITIES {
        return Err(ScenePlanError::TooManyEntities {
            scope: scope.to_owned(),
            kind: "total",
            count: raw.len(),
            max: MAX_SCENE_ENTITIES,
        });
    }
    let mut out = Vec::with_capacity(raw.len());
    for (idx, entity) in raw.into_iter().enumerate() {
        let entry_scope = format!("{scope} entity[{idx}]");
        out.push(validate_entity(entity, &entry_scope)?);
    }
    validate_entity_caps(&out, scope)?;
    Ok(out)
}

/// Converts ET Z-up Euler angles `[pitch, yaw, roll]` (degrees, id Tech 3 `AngleVectors`
/// convention) at eye position `pos` into a look-at target [`SCENE_SHOT_LOOK_DISTANCE`] units
/// ahead.
#[must_use]
pub fn angles_to_look_et(pos: Vec3, angles_deg: Vec3) -> Vec3 {
    let (sp, cp) = angles_deg.x.to_radians().sin_cos();
    let (sy, cy) = angles_deg.y.to_radians().sin_cos();
    let forward = Vec3::new(cp * cy, cp * sy, -sp);
    pos + forward * SCENE_SHOT_LOOK_DISTANCE
}

/// Converts a Bevy vertical perspective FOV (radians) back into ET's horizontal 4:3 FOV
/// (degrees, matching `cg_fov` and [`crate::hor_plus_fov`]).
#[must_use]
pub fn vertical_fov_rad_to_et_fov_deg(fov_y_rad: f32) -> f32 {
    if !(fov_y_rad > 0.0 && fov_y_rad < std::f32::consts::PI) {
        return 90.0;
    }
    let half_x = ((fov_y_rad * 0.5).tan() / 0.75).atan();
    (2.0 * half_x.to_degrees()).clamp(MIN_SCENE_FOV_DEG, MAX_SCENE_FOV_DEG)
}

fn clean_f32_2dp(v: f32) -> f32 {
    if !v.is_finite() {
        return 0.0;
    }
    let rounded = (v * 100.0).round() / 100.0;
    if rounded == 0.0 { 0.0 } else { rounded }
}

fn fmt_toml_f32(v: f32) -> String {
    let clean = clean_f32_2dp(v);
    let mut s = format!("{clean:.2}");
    while s.ends_with('0') && !s.ends_with(".0") {
        s.pop();
    }
    s
}

/// Formats a ready-to-paste `[[shot]]` TOML block for `scene_shot [name]` in ET Z-up space.
///
/// The emitted block round-trips directly through [`ScenePlan::parse_str`] when combined with a
/// `map = "..."` line.
#[must_use]
pub fn format_scene_shot_toml(name: &str, pos: Vec3, look: Vec3, fov: Option<f32>) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "[[shot]]");
    let _ = writeln!(out, "name = {}", json_escape(name));
    let _ = writeln!(
        out,
        "pos = [{}, {}, {}]",
        fmt_toml_f32(pos.x),
        fmt_toml_f32(pos.y),
        fmt_toml_f32(pos.z)
    );
    let _ = writeln!(
        out,
        "look = [{}, {}, {}]",
        fmt_toml_f32(look.x),
        fmt_toml_f32(look.y),
        fmt_toml_f32(look.z)
    );
    if let Some(fov_deg) = fov.filter(|f| f.is_finite()) {
        let clamped = fov_deg.clamp(MIN_SCENE_FOV_DEG, MAX_SCENE_FOV_DEG);
        let _ = writeln!(out, "fov = {}", fmt_toml_f32(clamped));
    }
    out
}

fn merge_case_insensitive_cvars(
    base: &BTreeMap<String, String>,
    overlay: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut out = base.clone();
    for (k, v) in overlay {
        let lower = k.to_ascii_lowercase();
        let existing_key = out
            .keys()
            .find(|ek| ek.to_ascii_lowercase() == lower)
            .cloned();
        if let Some(old) = existing_key
            && old != *k
        {
            out.remove(&old);
        }
        out.insert(k.clone(), v.clone());
    }
    out
}

impl ScenePlan {
    /// Reads, parses, and validates a scene TOML file from disk, enforcing
    /// [`MAX_SCENE_FILE_BYTES`] before allocating the full buffer.
    pub fn from_file(path: &Path) -> Result<Self, ScenePlanError> {
        let meta = std::fs::metadata(path).map_err(|source| ScenePlanError::Io {
            path: path.to_owned(),
            source,
        })?;
        if meta.len() > MAX_SCENE_FILE_BYTES as u64 {
            return Err(ScenePlanError::FileTooLarge {
                bytes: meta.len(),
                max_bytes: MAX_SCENE_FILE_BYTES,
            });
        }
        let text = std::fs::read_to_string(path).map_err(|source| ScenePlanError::Io {
            path: path.to_owned(),
            source,
        })?;
        Self::parse_str(&text)
    }

    /// Parses and validates a scene TOML string into a typed [`ScenePlan`].
    pub fn parse_str(text: &str) -> Result<Self, ScenePlanError> {
        if text.len() > MAX_SCENE_FILE_BYTES {
            return Err(ScenePlanError::FileTooLarge {
                bytes: text.len() as u64,
                max_bytes: MAX_SCENE_FILE_BYTES,
            });
        }
        let raw: RawSceneFile =
            toml::from_str(text).map_err(|e| ScenePlanError::TomlParse(e.to_string()))?;

        let preset = match raw.preset {
            Some(ref s) => Some(
                ScenePreset::parse(s).ok_or_else(|| ScenePlanError::InvalidPreset(s.clone()))?,
            ),
            None => None,
        };

        if let Some(w) = raw.width
            && !(MIN_SCENE_WIDTH..=MAX_SCENE_WIDTH).contains(&w)
        {
            return Err(ScenePlanError::InvalidResolution {
                width: raw.width,
                height: raw.height,
            });
        }
        if let Some(h) = raw.height
            && !(MIN_SCENE_HEIGHT..=MAX_SCENE_HEIGHT).contains(&h)
        {
            return Err(ScenePlanError::InvalidResolution {
                width: raw.width,
                height: raw.height,
            });
        }

        let out = match raw.out {
            Some(ref s) => Some(validate_out_path(s)?),
            None => None,
        };

        let default_map = match raw.map {
            Some(ref m) => {
                let trimmed = m.trim();
                if !is_valid_scene_ident(trimmed) {
                    return Err(ScenePlanError::InvalidMapName {
                        shot: "<top-level>".to_owned(),
                        value: m.clone(),
                    });
                }
                Some(trimmed.to_ascii_lowercase())
            }
            None => None,
        };

        let cvars = validate_cvars(&raw.cvars, "top-level cvars")?;

        let mut settle = SceneSettle::default();
        if let Some(raw_settle) = raw.settle {
            if let Some(frames) = raw_settle.frames {
                if !(1..=MAX_SETTLE_FRAMES).contains(&frames) {
                    return Err(ScenePlanError::InvalidSettle(format!(
                        "frames must be 1..={MAX_SETTLE_FRAMES} (got {frames})"
                    )));
                }
                settle.frames = frames;
            }
            if let Some(delay) = raw_settle.delay_secs {
                if !(0.0..=MAX_SETTLE_DELAY_SECS).contains(&delay) {
                    return Err(ScenePlanError::InvalidSettle(format!(
                        "delay_secs must be finite in 0.0..={MAX_SETTLE_DELAY_SECS} (got {delay})"
                    )));
                }
                settle.delay_secs = delay;
            }
        }

        let time = match raw.time {
            Some(raw_time) => validate_time(raw_time)?,
            None => SceneTime::default(),
        };

        let weather = match raw.weather {
            Some(raw_weather) => Some(validate_weather(raw_weather, "top-level")?),
            None => None,
        };
        let entities = validate_entities(raw.entity, "top-level")?;

        if raw.shot.is_empty() {
            return Err(ScenePlanError::EmptyShots);
        }
        if raw.shot.len() > MAX_SCENE_SHOTS {
            return Err(ScenePlanError::TooManyShots {
                count: raw.shot.len(),
                max: MAX_SCENE_SHOTS,
            });
        }

        let mut shots = Vec::with_capacity(raw.shot.len());
        let mut total_renders = 0usize;
        let mut seen_outputs = BTreeSet::new();

        for raw_shot in raw.shot {
            if !is_valid_scene_ident(&raw_shot.name) {
                return Err(ScenePlanError::InvalidIdentifier {
                    kind: "shot",
                    value: raw_shot.name,
                });
            }
            let map = match raw_shot.map {
                Some(ref m) => {
                    let trimmed = m.trim();
                    if !is_valid_scene_ident(trimmed) {
                        return Err(ScenePlanError::InvalidMapName {
                            shot: raw_shot.name,
                            value: m.clone(),
                        });
                    }
                    trimmed.to_ascii_lowercase()
                }
                None => default_map
                    .clone()
                    .ok_or_else(|| ScenePlanError::MissingMap {
                        shot: raw_shot.name.clone(),
                    })?,
            };

            let pos = validate_vec3(raw_shot.pos, &raw_shot.name, "pos")?;
            if raw_shot.look.is_some() && raw_shot.angles.is_some() {
                return Err(ScenePlanError::ConflictingPose {
                    shot: raw_shot.name,
                });
            }
            let (look, angles) = if let Some(raw_look) = raw_shot.look {
                let look = validate_vec3(raw_look, &raw_shot.name, "look")?;
                if (look - pos).length_squared() <= 1e-6 {
                    return Err(ScenePlanError::DegenerateLook {
                        shot: raw_shot.name,
                    });
                }
                (Some(look), None)
            } else if let Some(raw_angles) = raw_shot.angles {
                let angles = validate_vec3(raw_angles, &raw_shot.name, "angles")?;
                let look = angles_to_look_et(pos, angles);
                (Some(look), Some(angles))
            } else {
                (None, None)
            };

            let fov = match raw_shot.fov {
                Some(v) => {
                    if !v.is_finite() || !(MIN_SCENE_FOV_DEG..=MAX_SCENE_FOV_DEG).contains(&v) {
                        return Err(ScenePlanError::InvalidFov {
                            shot: raw_shot.name,
                            value: v,
                        });
                    }
                    Some(v)
                }
                None => None,
            };

            let shot_scope = format!("shot '{}' cvars", raw_shot.name);
            let shot_cvars = validate_cvars(&raw_shot.cvars, &shot_scope)?;

            if raw_shot.variants.len() > MAX_VARIANTS_PER_SHOT {
                return Err(ScenePlanError::TooManyVariants {
                    shot: raw_shot.name,
                    count: raw_shot.variants.len(),
                    max: MAX_VARIANTS_PER_SHOT,
                });
            }

            let mut variants = BTreeMap::new();
            for (vname, vcvars) in raw_shot.variants {
                if !is_valid_scene_ident(&vname) {
                    return Err(ScenePlanError::InvalidIdentifier {
                        kind: "variant",
                        value: vname,
                    });
                }
                let vscope = format!("shot '{}' variant '{}' cvars", raw_shot.name, vname);
                let validated = validate_cvars(&vcvars, &vscope)?;
                variants.insert(vname, validated);
            }

            let item_count = variants.len().max(1);
            total_renders = total_renders.saturating_add(item_count);
            if total_renders > MAX_SCENE_RENDERS {
                return Err(ScenePlanError::TooManyRenders {
                    count: total_renders,
                    max: MAX_SCENE_RENDERS,
                });
            }

            if variants.is_empty() {
                let file_name = format!("{}.png", raw_shot.name);
                if !seen_outputs.insert(file_name.to_ascii_lowercase()) {
                    return Err(ScenePlanError::DuplicateOutputName { file_name });
                }
            } else {
                for vname in variants.keys() {
                    let file_name = format!("{}_{}.png", raw_shot.name, vname);
                    if !seen_outputs.insert(file_name.to_ascii_lowercase()) {
                        return Err(ScenePlanError::DuplicateOutputName { file_name });
                    }
                }
            }

            let shot_weather = match raw_shot.weather {
                Some(rw) => {
                    let scope = format!("shot '{}'", raw_shot.name);
                    Some(validate_weather(rw, &scope)?)
                }
                None => None,
            };
            let shot_entities_scope = format!("shot '{}'", raw_shot.name);
            let shot_entities = validate_entities(raw_shot.entity, &shot_entities_scope)?;
            if !shot_entities.is_empty() && !entities.is_empty() {
                let mut combined = Vec::with_capacity(entities.len() + shot_entities.len());
                combined.extend(entities.iter().cloned());
                combined.extend(shot_entities.iter().cloned());
                validate_entity_caps(&combined, &shot_entities_scope)?;
            }

            shots.push(SceneShot {
                name: raw_shot.name,
                map,
                pos,
                look,
                angles,
                fov,
                cvars: shot_cvars,
                variants,
                weather: shot_weather,
                entities: shot_entities,
            });
        }

        // Group expanded render items by map while preserving first-seen map order so all shots
        // and variants on one map share a single map load.
        let mut map_order: Vec<String> = Vec::new();
        let mut by_map: BTreeMap<String, Vec<SceneRenderItem>> = BTreeMap::new();
        for (shot_index, shot) in shots.iter().enumerate() {
            if !by_map.contains_key(&shot.map) {
                map_order.push(shot.map.clone());
            }
            let bucket = by_map.entry(shot.map.clone()).or_default();
            let effective_weather = shot.weather.or(weather);
            let mut effective_entities = Vec::with_capacity(entities.len() + shot.entities.len());
            effective_entities.extend(entities.iter().cloned());
            effective_entities.extend(shot.entities.iter().cloned());
            if shot.variants.is_empty() {
                let effective_cvars = merge_case_insensitive_cvars(&cvars, &shot.cvars);
                bucket.push(SceneRenderItem {
                    shot_index,
                    shot_name: shot.name.clone(),
                    variant_name: None,
                    map: shot.map.clone(),
                    pos: shot.pos,
                    look: shot.look,
                    angles: shot.angles,
                    fov: shot.fov,
                    overrides: shot.cvars.clone(),
                    effective_cvars,
                    weather: effective_weather,
                    entities: effective_entities,
                    file_name: format!("{}.png", shot.name),
                });
            } else {
                for (vname, vcvars) in &shot.variants {
                    let overrides = merge_case_insensitive_cvars(&shot.cvars, vcvars);
                    let effective_cvars = merge_case_insensitive_cvars(&cvars, &overrides);
                    bucket.push(SceneRenderItem {
                        shot_index,
                        shot_name: shot.name.clone(),
                        variant_name: Some(vname.clone()),
                        map: shot.map.clone(),
                        pos: shot.pos,
                        look: shot.look,
                        angles: shot.angles,
                        fov: shot.fov,
                        overrides,
                        effective_cvars,
                        weather: effective_weather,
                        entities: effective_entities.clone(),
                        file_name: format!("{}_{}.png", shot.name, vname),
                    });
                }
            }
        }

        let mut render_queue = Vec::with_capacity(total_renders);
        for map in &map_order {
            if let Some(items) = by_map.remove(map) {
                render_queue.extend(items);
            }
        }

        Ok(Self {
            default_map,
            preset,
            width: raw.width,
            height: raw.height,
            out,
            cvars,
            settle,
            time,
            weather,
            entities,
            shots,
            render_queue,
            map_order,
        })
    }

    /// Formats `<out>/manifest.tsv` ready to pass directly to
    /// `cargo run -p etgold-client --example ab_diff -- diff <out>/manifest.tsv --out <dir>`.
    ///
    /// - Shots with 2 variants emit one `label\tpath_a\tpath_b` row (in sorted variant order,
    ///   e.g. `off` vs `on`).
    /// - Shots with 3+ variants pair the first variant against each subsequent variant as
    ///   `<shot>__<v0>_vs_<vi>\t<path_v0>\t<path_vi>`.
    /// - Shots with 0 or 1 variant are emitted as `#` comment lines so `ab_diff diff` skips
    ///   them cleanly without failing manifest validation.
    #[must_use]
    pub fn format_ab_diff_manifest_tsv(&self, out_dir: &Path) -> String {
        let mut out = String::from("# label\tpath_a\tpath_b\n");
        for shot in &self.shots {
            let variants: Vec<&str> = shot.variants.keys().map(String::as_str).collect();
            match variants.as_slice() {
                [] => {
                    let path = out_dir.join(format!("{}.png", shot.name));
                    let _ = writeln!(
                        out,
                        "# single-variant shot (not paired for ab_diff): {}\t{}",
                        shot.name,
                        path.display()
                    );
                }
                [only] => {
                    let path = out_dir.join(format!("{}_{}.png", shot.name, only));
                    let _ = writeln!(
                        out,
                        "# single-variant shot (not paired for ab_diff): {}_{}\t{}",
                        shot.name,
                        only,
                        path.display()
                    );
                }
                [a, b] => {
                    let path_a = out_dir.join(format!("{}_{}.png", shot.name, a));
                    let path_b = out_dir.join(format!("{}_{}.png", shot.name, b));
                    let _ = writeln!(
                        out,
                        "{}\t{}\t{}",
                        shot.name,
                        path_a.display(),
                        path_b.display()
                    );
                }
                [base, rest @ ..] => {
                    let path_a = out_dir.join(format!("{}_{}.png", shot.name, base));
                    for other in rest {
                        let path_b = out_dir.join(format!("{}_{}.png", shot.name, other));
                        let _ = writeln!(
                            out,
                            "{}__{}_vs_{}\t{}\t{}",
                            shot.name,
                            base,
                            other,
                            path_a.display(),
                            path_b.display()
                        );
                    }
                }
            }
        }
        out
    }
}

/// One captured image record written into `<out>/manifest.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneManifestEntry {
    /// Shot name.
    pub shot: String,
    /// Variant name, if any.
    pub variant: Option<String>,
    /// Loaded BSP map name.
    pub map: String,
    /// Output PNG path.
    pub file: String,
    /// Camera eye position in ET Z-up coordinates.
    pub pos: [f32; 3],
    /// Camera look-at target in ET Z-up coordinates, if set.
    pub look: Option<[f32; 3]>,
    /// Camera ET `[pitch, yaw, roll]` angles in degrees, if set.
    pub angles: Option<[f32; 3]>,
    /// Horizontal 4:3 FOV in degrees, if set.
    pub fov: Option<f32>,
    /// Effective scene + shot + variant cvar overrides active during capture.
    pub effective_cvars: BTreeMap<String, String>,
    /// Rendered settle frames before capture.
    pub frames: u32,
    /// Elapsed settle/capture time in seconds.
    pub capture_secs: f64,
    /// Per-render warnings (pipeline timeout, forced map reload, etc.).
    pub warnings: Vec<String>,
}

/// Top-level batch render manifest written to `<out>/manifest.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneManifest {
    /// Source `.toml` scene file path, if known.
    pub scene_file: Option<String>,
    /// Output directory containing the PNGs and manifests.
    pub out_dir: String,
    /// Active initial visual preset (`"etgold"` or `"classic"`).
    pub preset: String,
    /// Rendered framebuffer width in pixels.
    pub width: u32,
    /// Rendered framebuffer height in pixels.
    pub height: u32,
    /// Number of map loads performed during the batch.
    pub map_loads: u32,
    /// Effective deterministic presentation clock & seed configuration (#42).
    pub time: SceneTime,
    /// Captured image entries in render order.
    pub entries: Vec<SceneManifestEntry>,
    /// Batch-level warnings.
    pub warnings: Vec<String>,
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn json_f32(v: f32) -> String {
    if v.is_finite() {
        let clean = if v == 0.0 { 0.0 } else { v };
        format!("{clean:.4}")
    } else {
        "null".to_owned()
    }
}

fn json_f64(v: f64) -> String {
    if v.is_finite() {
        let clean = if v == 0.0 { 0.0 } else { v };
        format!("{clean:.6}")
    } else {
        "null".to_owned()
    }
}

fn json_vec3(v: [f32; 3]) -> String {
    format!(
        "[{}, {}, {}]",
        json_f32(v[0]),
        json_f32(v[1]),
        json_f32(v[2])
    )
}

impl SceneManifest {
    /// Serializes this manifest as formatted, valid JSON without requiring `serde_json`.
    #[must_use]
    pub fn to_json(&self) -> String {
        let mut s = String::from("{\n");
        match &self.scene_file {
            Some(path) => {
                let _ = writeln!(s, "  \"scene_file\": {},", json_escape(path));
            }
            None => s.push_str("  \"scene_file\": null,\n"),
        }
        let _ = writeln!(s, "  \"out_dir\": {},", json_escape(&self.out_dir));
        let _ = writeln!(s, "  \"preset\": {},", json_escape(&self.preset));
        let _ = writeln!(s, "  \"width\": {},", self.width);
        let _ = writeln!(s, "  \"height\": {},", self.height);
        let _ = writeln!(s, "  \"map_loads\": {},", self.map_loads);
        s.push_str("  \"time\": {\n");
        let _ = writeln!(s, "    \"mode\": {},", json_escape(self.time.mode_str()));
        match self.time.mode {
            SceneTimeMode::Live => {
                s.push_str("    \"frozen_ms\": null,\n");
                s.push_str("    \"fixed_step_ms\": null,\n");
                s.push_str("    \"start_ms\": null,\n");
            }
            SceneTimeMode::Frozen { ms } => {
                let _ = writeln!(s, "    \"frozen_ms\": {ms},");
                s.push_str("    \"fixed_step_ms\": null,\n");
                s.push_str("    \"start_ms\": null,\n");
            }
            SceneTimeMode::FixedStep { start_ms, step_ms } => {
                s.push_str("    \"frozen_ms\": null,\n");
                let _ = writeln!(s, "    \"fixed_step_ms\": {step_ms},");
                let _ = writeln!(s, "    \"start_ms\": {start_ms},");
            }
        }
        match self.time.seed {
            Some(seed) => {
                let _ = writeln!(s, "    \"seed\": {seed}");
            }
            None => s.push_str("    \"seed\": null\n"),
        }
        s.push_str("  },\n");

        if self.warnings.is_empty() {
            s.push_str("  \"warnings\": [],\n");
        } else {
            s.push_str("  \"warnings\": [\n");
            for (idx, w) in self.warnings.iter().enumerate() {
                let comma = if idx + 1 < self.warnings.len() {
                    ","
                } else {
                    ""
                };
                let _ = writeln!(s, "    {}{comma}", json_escape(w));
            }
            s.push_str("  ],\n");
        }

        if self.entries.is_empty() {
            s.push_str("  \"entries\": []\n");
        } else {
            s.push_str("  \"entries\": [\n");
            for (idx, entry) in self.entries.iter().enumerate() {
                let entry_comma = if idx + 1 < self.entries.len() {
                    ","
                } else {
                    ""
                };
                s.push_str("    {\n");
                let _ = writeln!(s, "      \"shot\": {},", json_escape(&entry.shot));
                match &entry.variant {
                    Some(v) => {
                        let _ = writeln!(s, "      \"variant\": {},", json_escape(v));
                    }
                    None => s.push_str("      \"variant\": null,\n"),
                }
                let _ = writeln!(s, "      \"map\": {},", json_escape(&entry.map));
                let _ = writeln!(s, "      \"file\": {},", json_escape(&entry.file));
                let _ = writeln!(s, "      \"pos\": {},", json_vec3(entry.pos));
                match entry.look {
                    Some(look) => {
                        let _ = writeln!(s, "      \"look\": {},", json_vec3(look));
                    }
                    None => s.push_str("      \"look\": null,\n"),
                }
                match entry.angles {
                    Some(angles) => {
                        let _ = writeln!(s, "      \"angles\": {},", json_vec3(angles));
                    }
                    None => s.push_str("      \"angles\": null,\n"),
                }
                match entry.fov {
                    Some(fov) => {
                        let _ = writeln!(s, "      \"fov\": {},", json_f32(fov));
                    }
                    None => s.push_str("      \"fov\": null,\n"),
                }
                if entry.effective_cvars.is_empty() {
                    s.push_str("      \"effective_cvars\": {},\n");
                } else {
                    s.push_str("      \"effective_cvars\": {\n");
                    let len = entry.effective_cvars.len();
                    for (ci, (k, v)) in entry.effective_cvars.iter().enumerate() {
                        let comma = if ci + 1 < len { "," } else { "" };
                        let _ =
                            writeln!(s, "        {}: {}{comma}", json_escape(k), json_escape(v));
                    }
                    s.push_str("      },\n");
                }
                let _ = writeln!(s, "      \"frames\": {},", entry.frames);
                let _ = writeln!(
                    s,
                    "      \"capture_secs\": {},",
                    json_f64(entry.capture_secs)
                );
                if entry.warnings.is_empty() {
                    s.push_str("      \"warnings\": []\n");
                } else {
                    s.push_str("      \"warnings\": [\n");
                    for (wi, w) in entry.warnings.iter().enumerate() {
                        let comma = if wi + 1 < entry.warnings.len() {
                            ","
                        } else {
                            ""
                        };
                        let _ = writeln!(s, "        {}{comma}", json_escape(w));
                    }
                    s.push_str("      ]\n");
                }
                let _ = writeln!(s, "    }}{entry_comma}");
            }
            s.push_str("  ]\n");
        }
        s.push_str("}\n");
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hor_plus_fov;

    #[test]
    fn parses_multi_shot_multi_variant_scene_and_groups_by_map() {
        let toml = r#"
map = "oasis"
preset = "etgold"
width = 1280
height = 720
out = "target/scenes/wall"
cvars = { cg_draw2D = 0, cg_drawGun = 0, s_volume = 0, r_gamma = 1.3, r_expIbl = true }

[settle]
frames = 20
delay_secs = 0.25

[[shot]]
name = "wall_sun"
pos = [1234, -560, 420]
look = [1300, -500, 400]
fov = 90
cvars = { r_expDirLightgrid = 1 }

  [shot.variants]
  off = { r_expSoftParticles = 0 }
  on = { r_expSoftParticles = 1 }

[[shot]]
name = "goldrush_bank"
map = "Goldrush"
pos = [100, 200, 300]
angles = [0, 90, 0]

[[shot]]
name = "oasis_courtyard"
pos = [500, 100, 220]
look = [600, 100, 200]
variants = { off = { r_expIbl = 0 }, on = { r_expIbl = 1 } }
"#;

        let plan = ScenePlan::parse_str(toml).expect("valid scene plan");
        assert_eq!(plan.default_map.as_deref(), Some("oasis"));
        assert_eq!(plan.preset, Some(ScenePreset::EtGold));
        assert_eq!(plan.width, Some(1280));
        assert_eq!(plan.height, Some(720));
        assert_eq!(plan.out, Some(PathBuf::from("target/scenes/wall")));
        assert_eq!(plan.settle.frames, 20);
        assert!((plan.settle.delay_secs - 0.25).abs() < 1e-9);
        assert_eq!(plan.cvars.get("cg_draw2D").map(String::as_str), Some("0"));
        assert_eq!(plan.cvars.get("r_gamma").map(String::as_str), Some("1.3"));
        assert_eq!(plan.cvars.get("r_expIbl").map(String::as_str), Some("1"));

        // First-seen map order: oasis first (grouping wall_sun + oasis_courtyard), then goldrush.
        assert_eq!(plan.map_order, vec!["oasis", "goldrush"]);
        assert_eq!(plan.render_queue.len(), 5);
        let filenames: Vec<&str> = plan
            .render_queue
            .iter()
            .map(|r| r.file_name.as_str())
            .collect();
        assert_eq!(
            filenames,
            vec![
                "wall_sun_off.png",
                "wall_sun_on.png",
                "oasis_courtyard_off.png",
                "oasis_courtyard_on.png",
                "goldrush_bank.png",
            ]
        );
        // Variant overrides shot and top-level in effective_cvars.
        let off_item = &plan.render_queue[0];
        assert_eq!(
            off_item
                .effective_cvars
                .get("r_expSoftParticles")
                .map(String::as_str),
            Some("0")
        );
        assert_eq!(
            off_item
                .effective_cvars
                .get("r_expDirLightgrid")
                .map(String::as_str),
            Some("1")
        );
        assert_eq!(
            off_item
                .effective_cvars
                .get("cg_draw2D")
                .map(String::as_str),
            Some("0")
        );
    }

    #[test]
    fn angles_convert_to_et_z_up_look_target() {
        let pos = Vec3::new(100.0, 200.0, 300.0);
        // Yaw = 0 faces +X (East), pitch = 0 level.
        let east = angles_to_look_et(pos, Vec3::new(0.0, 0.0, 0.0));
        assert!((east - (pos + Vec3::new(SCENE_SHOT_LOOK_DISTANCE, 0.0, 0.0))).length() < 1e-4);

        // Yaw = 90 faces +Y (North).
        let north = angles_to_look_et(pos, Vec3::new(0.0, 90.0, 0.0));
        assert!((north - (pos + Vec3::new(0.0, SCENE_SHOT_LOOK_DISTANCE, 0.0))).length() < 1e-4);

        // Pitch = -90 looks straight up (+Z).
        let up = angles_to_look_et(pos, Vec3::new(-90.0, 0.0, 0.0));
        assert!((up - (pos + Vec3::new(0.0, 0.0, SCENE_SHOT_LOOK_DISTANCE))).length() < 1e-4);
    }

    #[test]
    fn rejects_invalid_scene_inputs() {
        // Unknown key rejected by deny_unknown_fields.
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
bogus_key = 123
[[shot]]
name = "a"
pos = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::TomlParse(_)));
        assert!(err.to_string().contains("bogus_key"));

        // Missing map (neither top-level nor per-shot).
        let err = ScenePlan::parse_str(
            r#"
[[shot]]
name = "a"
pos = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::MissingMap { .. }));

        // Non-finite vector (NaN).
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
[[shot]]
name = "a"
pos = [nan, 0.0, 0.0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::InvalidVector { .. }));

        // Conflicting look + angles.
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
[[shot]]
name = "a"
pos = [0, 0, 0]
look = [100, 0, 0]
angles = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::ConflictingPose { .. }));

        // Path traversal in shot name and variant name.
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
[[shot]]
name = "../escape"
pos = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::InvalidIdentifier { .. }));

        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
[[shot]]
name = "ok"
pos = [0, 0, 0]
[shot.variants]
"bad/name" = { r_gamma = 1.0 }
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::InvalidIdentifier { .. }));

        // Bad resolution.
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
width = 16000
height = 720
[[shot]]
name = "a"
pos = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::InvalidResolution { .. }));

        // Forbidden fs_homepath in scene cvars.
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
cvars = { fs_homepath = "/home/user/.etgold" }
[[shot]]
name = "a"
pos = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::ForbiddenCvar { .. }));

        // Absurd shot count (> MAX_SCENE_SHOTS).
        let mut huge = String::from("map = \"oasis\"\n");
        for i in 0..=MAX_SCENE_SHOTS {
            let _ = writeln!(huge, "[[shot]]\nname = \"s{i}\"\npos = [0, 0, 0]");
        }
        let err = ScenePlan::parse_str(&huge).unwrap_err();
        assert!(matches!(err, ScenePlanError::TooManyShots { .. }));

        // Duplicate output filename (shot "a_b" collides with shot "a" variant "b").
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
[[shot]]
name = "a_b"
pos = [0, 0, 0]
[[shot]]
name = "a"
pos = [10, 0, 0]
[shot.variants]
b = { r_gamma = 1.2 }
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::DuplicateOutputName { .. }));
    }

    #[test]
    fn formats_ab_diff_manifest_tsv_and_json() {
        let toml = r#"
map = "oasis"
[[shot]]
name = "wall"
pos = [10, 20, 30]
look = [110, 20, 30]
[shot.variants]
off = { r_expIbl = 0 }
on = { r_expIbl = 1 }

[[shot]]
name = "triple"
pos = [10, 20, 30]
[shot.variants]
a = { r_gamma = 1.0 }
b = { r_gamma = 1.2 }
c = { r_gamma = 1.4 }

[[shot]]
name = "solo"
pos = [10, 20, 30]
"#;
        let plan = ScenePlan::parse_str(toml).expect("valid");
        let tsv = plan.format_ab_diff_manifest_tsv(Path::new("target/scenes/test"));
        let data_lines: Vec<&str> = tsv
            .lines()
            .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
            .collect();
        assert_eq!(data_lines.len(), 3);
        assert_eq!(
            data_lines[0],
            "wall\ttarget/scenes/test/wall_off.png\ttarget/scenes/test/wall_on.png"
        );
        assert_eq!(
            data_lines[1],
            "triple__a_vs_b\ttarget/scenes/test/triple_a.png\ttarget/scenes/test/triple_b.png"
        );
        assert_eq!(
            data_lines[2],
            "triple__a_vs_c\ttarget/scenes/test/triple_a.png\ttarget/scenes/test/triple_c.png"
        );
        assert!(tsv.contains("# single-variant shot"));

        let mut cvars = BTreeMap::new();
        cvars.insert("r_expIbl".to_owned(), "1".to_owned());
        let manifest = SceneManifest {
            scene_file: Some("scenes/wall.toml".to_owned()),
            out_dir: "target/scenes/test".to_owned(),
            preset: "etgold".to_owned(),
            width: 1280,
            height: 720,
            map_loads: 1,
            time: SceneTime {
                mode: SceneTimeMode::Frozen { ms: 12_000 },
                seed: Some(7),
            },
            entries: vec![SceneManifestEntry {
                shot: "wall".to_owned(),
                variant: Some("on".to_owned()),
                map: "oasis".to_owned(),
                file: "target/scenes/test/wall_on.png".to_owned(),
                pos: [10.0, 20.0, 30.0],
                look: Some([110.0, 20.0, 30.0]),
                angles: None,
                fov: Some(90.0),
                effective_cvars: cvars,
                frames: 16,
                capture_secs: 0.42,
                warnings: vec![],
            }],
            warnings: vec![],
        };
        let json = manifest.to_json();
        assert!(json.starts_with('{'));
        assert!(json.trim_end().ends_with('}'));
        assert!(json.contains("\"map_loads\": 1"));
        assert!(json.contains("\"mode\": \"frozen\""));
        assert!(json.contains("\"frozen_ms\": 12000"));
        assert!(json.contains("\"seed\": 7"));
        assert!(json.contains("\"shot\": \"wall\""));
        assert!(json.contains("\"variant\": \"on\""));
        assert!(json.contains("\"r_expIbl\": \"1\""));
    }

    #[test]
    fn parses_time_block_frozen_fixed_step_and_seed_variants() {
        // Frozen timestamp + seed via `[time]` section.
        let frozen = ScenePlan::parse_str(
            r#"
map = "oasis"

[time]
frozen_ms = 12000
seed = 7

[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .expect("valid frozen [time]");
        assert_eq!(
            frozen.time,
            SceneTime {
                mode: SceneTimeMode::Frozen { ms: 12_000 },
                seed: Some(7),
            }
        );
        assert!(frozen.time.is_deterministic());
        assert!(!frozen.time.is_live_unseeded());

        // Inline table syntax `time = { ... }` also parses cleanly.
        let inline = ScenePlan::parse_str(
            r#"
map = "oasis"
time = { frozen_ms = 0, seed = 42 }

[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .expect("valid inline time");
        assert_eq!(
            inline.time,
            SceneTime {
                mode: SceneTimeMode::Frozen { ms: 0 },
                seed: Some(42),
            }
        );

        // Fixed-step mode with explicit start_ms and seed.
        let fixed = ScenePlan::parse_str(
            r#"
map = "oasis"

[time]
fixed_step_ms = 16
start_ms = 12000
seed = 99

[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .expect("valid fixed_step [time]");
        assert_eq!(
            fixed.time,
            SceneTime {
                mode: SceneTimeMode::FixedStep {
                    start_ms: 12_000,
                    step_ms: 16,
                },
                seed: Some(99),
            }
        );

        // Fixed-step mode defaults start_ms to 0 when omitted.
        let fixed_default_start = ScenePlan::parse_str(
            r#"
map = "oasis"
time = { fixed_step_ms = 20 }

[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .expect("valid fixed_step default start");
        assert_eq!(
            fixed_default_start.time,
            SceneTime {
                mode: SceneTimeMode::FixedStep {
                    start_ms: 0,
                    step_ms: 20,
                },
                seed: None,
            }
        );

        // Seed-only `[time]` keeps Live mode with deterministic VFX seed.
        let seed_only = ScenePlan::parse_str(
            r#"
map = "oasis"
time = { seed = 1337 }

[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .expect("valid seed-only [time]");
        assert_eq!(
            seed_only.time,
            SceneTime {
                mode: SceneTimeMode::Live,
                seed: Some(1337),
            }
        );
        assert!(!seed_only.time.is_deterministic());
        assert!(!seed_only.time.is_live_unseeded());
    }

    #[test]
    fn rejects_invalid_and_mutually_exclusive_time_configs() {
        // Mutually exclusive `frozen_ms` and `fixed_step_ms`.
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
[time]
frozen_ms = 12000
fixed_step_ms = 16
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::InvalidTime(_)));

        // `start_ms` cannot combine with `frozen_ms`.
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
[time]
frozen_ms = 12000
start_ms = 1000
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::InvalidTime(_)));

        // `start_ms` without `fixed_step_ms`.
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
[time]
start_ms = 12000
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::InvalidTime(_)));

        // `fixed_step_ms = 0` rejected.
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
[time]
fixed_step_ms = 0
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::InvalidTime(_)));

        // `fixed_step_ms` above cap rejected.
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
[time]
fixed_step_ms = 1001
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::InvalidTime(_)));

        // `frozen_ms` above cap rejected.
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
[time]
frozen_ms = 90000000
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::InvalidTime(_)));

        // Unknown field inside `[time]` rejected by deny_unknown_fields.
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
[time]
frozen_ms = 1000
bogus = 5
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::TomlParse(_)));
    }

    #[test]
    fn scene_shot_toml_round_trips_and_preserves_fov() {
        let pos = Vec3::new(1234.25, -560.5, 420.0);
        let look = pos + Vec3::new(0.8, 0.6, 0.0) * SCENE_SHOT_LOOK_DISTANCE;
        let fov_y_rad = hor_plus_fov(105.0, 1600.0, 900.0).1.to_radians();
        let recovered_fov = vertical_fov_rad_to_et_fov_deg(fov_y_rad);
        assert!((recovered_fov - 105.0).abs() < 1e-3);

        let block = format_scene_shot_toml("courtyard_1", pos, look, Some(recovered_fov));
        let full = format!("map = \"oasis\"\n\n{block}");
        let plan = ScenePlan::parse_str(&full).expect("scene_shot block must parse cleanly");
        assert_eq!(plan.shots.len(), 1);
        let shot = &plan.shots[0];
        assert_eq!(shot.name, "courtyard_1");
        assert!((shot.pos - pos).length() < 0.02);
        assert!((shot.look.expect("look") - look).length() < 0.02);
        assert!((shot.fov.expect("fov") - 105.0).abs() < 0.02);
    }

    #[test]
    fn parses_synthetic_entities_and_weather_top_level_and_per_shot() {
        let toml = r#"
map = "oasis"

[weather]
kind = "rain"
intensity = 0.75

[[entity]]
kind = "player"
team = "axis"
class = "soldier"
weapon = "flamethrower"
pos = [1250, -520, 384]
angles = [0, 180, 0]
legs = "idle"
torso = "stand"
firing = true
rank = 4

[[entity]]
kind = "model"
model = "models/mapobjects/tanks_sd/jagdpanther.md3"
pos = [1320, -480, 384]
angles = [0, 90, 0]
scale = 1.25
skin = "models/mapobjects/tanks_sd/jagdpanther.skin"

[[entity]]
kind = "effect"
etgfx = "explosion_grenade"
pos = [1290, -540, 380]
at_ms = 250
dir = [0, 0, 2]
scale = 1.5

[[entity]]
kind = "dlight"
pos = [1290, -540, 410]
color = [1.5, 0.6, -0.1]
radius = 320
intensity = 2.0

[[shot]]
name = "courtyard"
pos = [1100, -520, 440]
look = [1280, -520, 400]

  [shot.weather]
  kind = "snow"

  [[shot.entity]]
  kind = "player"
  team = "allies"
  class = "medic"
  pos = [1200, -500, 384]
  legs = 12
"#;

        let plan = ScenePlan::parse_str(toml).expect("valid synthetic scene");
        assert_eq!(
            plan.weather,
            Some(SceneWeather {
                kind: SceneWeatherKind::Rain,
                intensity: 0.75,
            })
        );
        assert_eq!(plan.entities.len(), 4);

        match &plan.entities[0] {
            SceneEntity::Player(p) => {
                assert_eq!(p.team, Team::Axis);
                assert_eq!(p.class, PlayerClass::Soldier);
                assert_eq!(p.weapon, crate::weapons::WeaponId::Flamethrower);
                assert_eq!(p.pos, Vec3::new(1250.0, -520.0, 384.0));
                assert_eq!(p.angles, Vec3::new(0.0, 180.0, 0.0));
                assert_eq!(p.legs, Some(SceneAnimRef::Name("idle".to_owned())));
                assert_eq!(p.torso, Some(SceneAnimRef::Name("stand".to_owned())));
                assert!(p.firing);
                assert_eq!(p.rank, 4);
            }
            other => panic!("expected player, got {other:?}"),
        }
        match &plan.entities[1] {
            SceneEntity::Model(m) => {
                assert_eq!(m.model, "models/mapobjects/tanks_sd/jagdpanther.md3");
                assert!((m.scale - 1.25).abs() < 1e-6);
                assert_eq!(
                    m.skin.as_deref(),
                    Some("models/mapobjects/tanks_sd/jagdpanther.skin")
                );
            }
            other => panic!("expected model, got {other:?}"),
        }
        match &plan.entities[2] {
            SceneEntity::Effect(e) => {
                assert_eq!(e.etgfx, "explosion_grenade");
                assert_eq!(e.at_ms, 250);
                assert!((e.dir - Vec3::Z).length() < 1e-5);
                assert!((e.scale - 1.5).abs() < 1e-6);
            }
            other => panic!("expected effect, got {other:?}"),
        }
        match &plan.entities[3] {
            SceneEntity::Dlight(d) => {
                assert_eq!(d.color, [1.0, 0.6, 0.0]);
                assert!((d.radius - 320.0).abs() < 1e-6);
                assert!((d.intensity - 2.0).abs() < 1e-6);
            }
            other => panic!("expected dlight, got {other:?}"),
        }

        // Per-shot weather overrides top-level weather and appends per-shot entities.
        let item = &plan.render_queue[0];
        assert_eq!(
            item.weather,
            Some(SceneWeather {
                kind: SceneWeatherKind::Snow,
                intensity: 1.0,
            })
        );
        assert_eq!(item.entities.len(), 5);
        match &item.entities[4] {
            SceneEntity::Player(p) => {
                assert_eq!(p.team, Team::Allies);
                assert_eq!(p.class, PlayerClass::Medic);
                assert_eq!(p.weapon, crate::weapons::WeaponId::Thompson);
                assert_eq!(p.legs, Some(SceneAnimRef::Index(12)));
            }
            other => panic!("expected shot player, got {other:?}"),
        }
    }

    #[test]
    fn rejects_invalid_synthetic_entities_weather_and_caps() {
        // Unknown field inside [[entity]] rejected by deny_unknown_fields.
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
[[entity]]
kind = "dlight"
pos = [0, 0, 0]
color = [1, 1, 1]
radius = 128
bogus = true
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::TomlParse(_)));

        // Unknown weather kind rejected.
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
[weather]
kind = "hail"
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::InvalidWeather { .. }));

        // Path traversal in model rejected.
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
[[entity]]
kind = "model"
model = "../secret.md3"
pos = [0, 0, 0]
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::InvalidEntity { .. }));

        // Non-finite dlight pos rejected.
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
[[entity]]
kind = "dlight"
pos = [nan, 0.0, 0.0]
color = [1, 1, 1]
radius = 200
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::InvalidEntity { .. }));

        // Zero dlight radius rejected.
        let err = ScenePlan::parse_str(
            r#"
map = "oasis"
[[entity]]
kind = "dlight"
pos = [0, 0, 0]
color = [1, 1, 1]
radius = 0
[[shot]]
name = "s1"
pos = [0, 0, 0]
"#,
        )
        .unwrap_err();
        assert!(matches!(err, ScenePlanError::InvalidEntity { .. }));

        // Effect rate cap (> MAX_SCENE_EFFECTS_PER_SEC within 1000ms).
        let mut burst = String::from("map = \"oasis\"\n");
        for i in 0..=MAX_SCENE_EFFECTS_PER_SEC {
            let _ = writeln!(
                burst,
                "[[entity]]\nkind = \"effect\"\netgfx = \"sparks\"\npos = [0, 0, 0]\nat_ms = {}",
                i * 10
            );
        }
        burst.push_str("[[shot]]\nname = \"s1\"\npos = [0, 0, 0]\n");
        let err = ScenePlan::parse_str(&burst).unwrap_err();
        assert!(matches!(err, ScenePlanError::EffectRateExceeded { .. }));

        // Too many dlights (> MAX_SCENE_DLIGHTS).
        let mut too_many_lights = String::from("map = \"oasis\"\n");
        for _ in 0..=MAX_SCENE_DLIGHTS {
            too_many_lights.push_str(
                "[[entity]]\nkind = \"dlight\"\npos = [0, 0, 0]\ncolor = [1, 1, 1]\nradius = 128\n",
            );
        }
        too_many_lights.push_str("[[shot]]\nname = \"s1\"\npos = [0, 0, 0]\n");
        let err = ScenePlan::parse_str(&too_many_lights).unwrap_err();
        assert!(matches!(
            err,
            ScenePlanError::TooManyEntities { kind: "dlight", .. }
        ));
    }
}
