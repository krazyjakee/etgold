//! Bevy-free map event, scenario, and inline-brush state overrides for `--scene` & `--watch`.
//!
//! All spatial values (`pos`, `offset`, `angles`) remain in id Tech 3 Z-up space.

use glam::Vec3;
use serde::Deserialize;

use super::types::ScenePlanError;

/// Maximum inline brush overrides permitted in one scene state.
pub const MAX_SCENE_BRUSH_OVERRIDES: usize = 64;
/// Maximum byte length of a brush target identifier (`targetname`, `scriptname`, or `*N`).
pub const MAX_BRUSH_TARGET_LEN: usize = 128;

/// Position along an escort track.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SceneTrainPosition {
    /// Distance in Quake units along the escort path.
    Distance(f32),
    /// Normalized fraction `0.0..=1.0` of the track finish distance.
    Fraction(f32),
    /// Checkpoint index (`0` = start, `1` = first checkpoint, `2` = second checkpoint, ...).
    Checkpoint(usize),
    /// Exact finish distance (`cfg.finish()`).
    Finish,
    /// Post-finish Axis ending cutscene runout at `elapsed_secs` seconds.
    Runout { elapsed_secs: f32 },
}

/// Avalanche event state for escort scenarios.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SceneAvalancheState {
    /// Avalanche has not been triggered (`nd_drift` hidden).
    Idle,
    /// Active avalanche powder front at normalized progress `0.0..=1.0`.
    Sliding { progress: f32 },
    /// Deposited solid snow bank across the road (`slide = -1`).
    Buried,
}

/// Bridge span state for escort scenarios.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SceneSpanState {
    /// Bridge intact at its authored pose.
    Intact,
    /// Bridge falling at `elapsed_secs` seconds into the Allied ending cutscene.
    Falling { elapsed_secs: f32 },
    /// Bridge fully collapsed / hidden.
    Collapsed,
}

/// Fog override for offline scene and `--watch` captures.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SceneFogState {
    /// Follow the scenario storm state (storm fog while storm > 0, else map default).
    Default,
    /// Force scenario storm fog on (`cfg.fog`).
    ScenarioOn,
    /// Clear server/scenario fog completely.
    Off,
    /// Explicit `[near, far, density, r, g, b]` fog values (applied immediately).
    Custom([f32; 6]),
}

/// Dispatch pickup item state for escort scenarios.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ScenePickupState {
    /// No dispatch pickup visible.
    None,
    /// Pickup ready at the sender desk (`sender - Z * 36`).
    Ready,
    /// Pickup dropped at an explicit ET Z-up position.
    Dropped(Vec3),
}

/// Team identifier for escort scenario endings and cutscenes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SceneScenarioTeam {
    Axis,
    Allies,
}

impl SceneScenarioTeam {
    /// Parses `"axis"` or `"allies"` (case-insensitive).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "axis" => Some(Self::Axis),
            "allies" => Some(Self::Allies),
            _ => None,
        }
    }
}

/// Explicit inline BSP brush override (`targetname`, `scriptname`, or `*N`).
#[derive(Debug, Clone, PartialEq)]
pub struct SceneBrushOverride {
    /// `targetname`, `scriptname`, or `*N` inline model selector.
    pub target: String,
    /// Optional visibility override (`Some(true)` = show, `Some(false)` = hide).
    pub visible: Option<bool>,
    /// Optional absolute ET Z-up origin override.
    pub pos: Option<Vec3>,
    /// Optional relative ET Z-up offset added to the brush's initial map position.
    pub offset: Option<Vec3>,
    /// Optional ET `[pitch, yaw, roll]` orientation in degrees.
    pub angles: Option<Vec3>,
}

/// Declarative and live-editable map event / scenario object state.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SceneEventState {
    /// Articulated escort train placement along its track.
    pub train: Option<SceneTrainPosition>,
    /// Avalanche slide / snow drift state.
    pub avalanche: Option<SceneAvalancheState>,
    /// Blizzard storm strength in `0.0..=1.0` (`Some(0.0)` = off, `Some(1.0)` = full storm).
    pub storm: Option<f32>,
    /// Fog override (takes precedence over storm's automatic fog when set to `Off`/`Custom`).
    pub fog: Option<SceneFogState>,
    /// Camp bonfire active flag.
    pub fire: Option<bool>,
    /// Bridge countdown remaining seconds (`Some(0.0)` = off, `Some(s > 0.0)` = alarm active).
    pub countdown_secs: Option<f32>,
    /// Bridge span intact / falling / collapsed state.
    pub span: Option<SceneSpanState>,
    /// Dispatch orders pickup state.
    pub pickup: Option<ScenePickupState>,
    /// Winner state (`Some(None)` = none, `Some(Some(team))` = winner).
    pub winner: Option<Option<SceneScenarioTeam>>,
    /// Explicit named inline BSP brush overrides (applied after scenario presets).
    pub brushes: Vec<SceneBrushOverride>,
}

impl SceneEventState {
    /// Returns `true` when no scenario or brush state overrides are present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.train.is_none()
            && self.avalanche.is_none()
            && self.storm.is_none()
            && self.fog.is_none()
            && self.fire.is_none()
            && self.countdown_secs.is_none()
            && self.span.is_none()
            && self.pickup.is_none()
            && self.winner.is_none()
            && self.brushes.is_empty()
    }

    /// Returns `true` when any scenario-level field (other than standalone brush/fog overrides)
    /// is set and should synthesize the map's scenario configstring.
    #[must_use]
    pub fn has_scenario_fields(&self) -> bool {
        self.train.is_some()
            || self.avalanche.is_some()
            || self.storm.is_some()
            || self.fire.is_some()
            || self.countdown_secs.is_some()
            || self.span.is_some()
            || self.pickup.is_some()
            || self.winner.is_some()
    }

    /// Applies `overlay` on top of `self`, returning a merged state.
    ///
    /// Brush overrides with the same target (case-insensitive) are merged field-by-field; new
    /// targets are appended up to [`MAX_SCENE_BRUSH_OVERRIDES`].
    #[must_use]
    pub fn merged_with(&self, overlay: &Self) -> Self {
        let mut out = self.clone();
        if overlay.train.is_some() {
            out.train = overlay.train;
        }
        if overlay.avalanche.is_some() {
            out.avalanche = overlay.avalanche;
        }
        if overlay.storm.is_some() {
            out.storm = overlay.storm;
        }
        if overlay.fog.is_some() {
            out.fog = overlay.fog;
        }
        if overlay.fire.is_some() {
            out.fire = overlay.fire;
        }
        if overlay.countdown_secs.is_some() {
            out.countdown_secs = overlay.countdown_secs;
        }
        if overlay.span.is_some() {
            out.span = overlay.span;
        }
        if overlay.pickup.is_some() {
            out.pickup = overlay.pickup;
        }
        if overlay.winner.is_some() {
            out.winner = overlay.winner;
        }
        for brush in &overlay.brushes {
            out.upsert_brush(brush.clone());
        }
        out
    }

    /// Inserts or merges a brush override by case-insensitive target name.
    pub fn upsert_brush(&mut self, incoming: SceneBrushOverride) {
        if let Some(existing) = self
            .brushes
            .iter_mut()
            .find(|b| b.target.eq_ignore_ascii_case(&incoming.target))
        {
            if incoming.visible.is_some() {
                existing.visible = incoming.visible;
            }
            if incoming.pos.is_some() {
                existing.pos = incoming.pos;
                existing.offset = None;
            }
            if incoming.offset.is_some() {
                existing.offset = incoming.offset;
                existing.pos = None;
            }
            if incoming.angles.is_some() {
                existing.angles = incoming.angles;
            }
        } else if self.brushes.len() < MAX_SCENE_BRUSH_OVERRIDES {
            self.brushes.push(incoming);
        }
    }

    /// Removes any brush override for `target` (case-insensitive). Returns `true` if removed.
    pub fn remove_brush(&mut self, target: &str) -> bool {
        let before = self.brushes.len();
        self.brushes
            .retain(|b| !b.target.eq_ignore_ascii_case(target));
        self.brushes.len() != before
    }

    /// Applies an ending cutscene preset (`axis` train runout or `allies` bridge collapse).
    pub fn apply_cutscene(&mut self, team: SceneScenarioTeam, elapsed_secs: f32) {
        let secs = elapsed_secs.max(0.0);
        match team {
            SceneScenarioTeam::Axis => {
                self.train = Some(SceneTrainPosition::Runout { elapsed_secs: secs });
                self.winner = Some(Some(SceneScenarioTeam::Axis));
            }
            SceneScenarioTeam::Allies => {
                self.span = Some(SceneSpanState::Falling { elapsed_secs: secs });
                self.winner = Some(Some(SceneScenarioTeam::Allies));
            }
        }
    }
}

/// Parses a train position string (`"start"`, `"cp1"`, `"cp2"`, `"finish"`, `"50%"`,
/// `"runout:3.5"`, or a finite numeric distance in Quake units).
pub fn parse_train_position_str(raw: &str) -> Result<SceneTrainPosition, String> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower == "start" {
        return Ok(SceneTrainPosition::Checkpoint(0));
    }
    if lower == "finish" || lower == "end" {
        return Ok(SceneTrainPosition::Finish);
    }
    if let Some(rest) = lower.strip_prefix("cp") {
        let idx = rest.parse::<usize>().map_err(|_| {
            format!("invalid train checkpoint '{raw}' (expected cp0, cp1, cp2, ...)")
        })?;
        if idx > 16 {
            return Err(format!("train checkpoint index too large: {idx}"));
        }
        return Ok(SceneTrainPosition::Checkpoint(idx));
    }
    if let Some(rest) = lower.strip_prefix("runout:") {
        let secs = rest
            .parse::<f32>()
            .map_err(|_| format!("invalid train runout seconds in '{raw}'"))?;
        if !secs.is_finite() || !(0.0..=600.0).contains(&secs) {
            return Err(format!(
                "train runout seconds must be in 0..=600 (got {secs})"
            ));
        }
        return Ok(SceneTrainPosition::Runout { elapsed_secs: secs });
    }
    if let Some(pct_str) = lower.strip_suffix('%') {
        let pct = pct_str
            .trim()
            .parse::<f32>()
            .map_err(|_| format!("invalid train percentage '{raw}'"))?;
        if !pct.is_finite() || !(0.0..=100.0).contains(&pct) {
            return Err(format!("train percentage must be in 0..=100 (got {pct})"));
        }
        return Ok(SceneTrainPosition::Fraction(pct * 0.01));
    }
    let dist = trimmed.parse::<f32>().map_err(|_| {
        format!(
            "invalid train position '{raw}' \
                 (expected distance, 'start', 'cp1', 'cp2', 'finish', '50%', or 'runout:<secs>')"
        )
    })?;
    if !dist.is_finite() || !(-65_536.0..=262_144.0).contains(&dist) {
        return Err(format!("train distance out of range: {dist}"));
    }
    Ok(SceneTrainPosition::Distance(dist))
}

/// Parses an avalanche state string (`"idle"`, `"sliding"`, `"sliding:0.5"`, or `"buried"`).
pub fn parse_avalanche_state_str(raw: &str) -> Result<SceneAvalancheState, String> {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "idle" | "clear" | "off" | "none" => Ok(SceneAvalancheState::Idle),
        "buried" | "done" | "solid" | "on" => Ok(SceneAvalancheState::Buried),
        "sliding" | "active" => Ok(SceneAvalancheState::Sliding { progress: 0.5 }),
        _ => {
            if let Some(rest) = lower.strip_prefix("sliding:") {
                let progress = rest
                    .parse::<f32>()
                    .map_err(|_| format!("invalid avalanche progress in '{raw}'"))?;
                if !progress.is_finite() || !(0.0..=1.0).contains(&progress) {
                    return Err(format!(
                        "avalanche progress must be in 0.0..=1.0 (got {progress})"
                    ));
                }
                Ok(SceneAvalancheState::Sliding { progress })
            } else {
                Err(format!(
                    "invalid avalanche state '{raw}' \
                     (expected 'idle', 'sliding', 'sliding:<0..1>', or 'buried')"
                ))
            }
        }
    }
}

/// Parses a bridge span state string (`"intact"`, `"collapsed"`, or `"falling:<secs>"`).
pub fn parse_span_state_str(raw: &str) -> Result<SceneSpanState, String> {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "intact" | "up" | "default" => Ok(SceneSpanState::Intact),
        "collapsed" | "down" | "destroyed" | "hidden" => Ok(SceneSpanState::Collapsed),
        "falling" => Ok(SceneSpanState::Falling { elapsed_secs: 2.5 }),
        _ => {
            if let Some(rest) = lower.strip_prefix("falling:") {
                let secs = rest
                    .parse::<f32>()
                    .map_err(|_| format!("invalid span falling seconds in '{raw}'"))?;
                if !secs.is_finite() || !(0.0..=60.0).contains(&secs) {
                    return Err(format!(
                        "span falling seconds must be in 0..=60 (got {secs})"
                    ));
                }
                Ok(SceneSpanState::Falling { elapsed_secs: secs })
            } else {
                Err(format!(
                    "invalid span state '{raw}' \
                     (expected 'intact', 'falling', 'falling:<secs>', or 'collapsed')"
                ))
            }
        }
    }
}

/// Parses a cutscene shorthand string (`"axis:<secs>"` or `"allies:<secs>"`).
pub fn parse_cutscene_str(raw: &str) -> Result<(SceneScenarioTeam, f32), String> {
    let trimmed = raw.trim();
    let (team_str, secs_str) = trimmed.split_once(':').ok_or_else(|| {
        format!("invalid cutscene '{raw}' (expected 'axis:<secs>' or 'allies:<secs>')")
    })?;
    let team = SceneScenarioTeam::parse(team_str).ok_or_else(|| {
        format!("invalid cutscene team '{team_str}' (expected 'axis' or 'allies')")
    })?;
    let secs = secs_str
        .trim()
        .parse::<f32>()
        .map_err(|_| format!("invalid cutscene seconds in '{raw}'"))?;
    if !secs.is_finite() || !(0.0..=600.0).contains(&secs) {
        return Err(format!("cutscene seconds must be in 0..=600 (got {secs})"));
    }
    Ok((team, secs))
}

/// Validates a brush target identifier (`targetname`, `scriptname`, or `*N`).
pub fn validate_brush_target(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_BRUSH_TARGET_LEN {
        return Err(format!(
            "brush target must be 1..={MAX_BRUSH_TARGET_LEN} bytes (got '{}')",
            raw
        ));
    }
    if trimmed
        .bytes()
        .any(|b| b <= 0x20 || b == 0x7f || matches!(b, b'"' | b';' | b'\\'))
    {
        return Err(format!(
            "brush target '{}' contains invalid characters",
            raw
        ));
    }
    Ok(trimmed.to_owned())
}

// ============================================================================
// Raw TOML Deserialization + Validation for `[state]` / `[shot.state]`
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum RawTrainPos {
    Number(f32),
    Str(String),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum RawStormVal {
    Bool(bool),
    Float(f32),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum RawCountdownVal {
    Bool(bool),
    Secs(f32),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum RawFogVal {
    Str(String),
    Custom([f32; 6]),
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum RawPickupVal {
    Str(String),
    Pos([f32; 3]),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawBrushOverride {
    pub(super) target: String,
    pub(super) visible: Option<bool>,
    pub(super) pos: Option<[f32; 3]>,
    pub(super) offset: Option<[f32; 3]>,
    pub(super) angles: Option<[f32; 3]>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct RawSceneState {
    pub(super) train: Option<RawTrainPos>,
    pub(super) avalanche: Option<String>,
    pub(super) storm: Option<RawStormVal>,
    pub(super) fog: Option<RawFogVal>,
    pub(super) fire: Option<bool>,
    pub(super) countdown: Option<RawCountdownVal>,
    pub(super) span: Option<String>,
    pub(super) pickup: Option<RawPickupVal>,
    pub(super) winner: Option<String>,
    pub(super) cutscene: Option<String>,
    #[serde(default)]
    pub(super) brush: Vec<RawBrushOverride>,
}

pub(super) fn validate_scene_state(
    raw: RawSceneState,
    scope: &str,
) -> Result<SceneEventState, ScenePlanError> {
    let err = |reason: String| ScenePlanError::InvalidState {
        scope: scope.to_owned(),
        reason,
    };

    let mut out = SceneEventState::default();

    // Expand `cutscene` first so explicit `train` / `span` / `winner` fields can override it.
    if let Some(ref cs) = raw.cutscene {
        let (team, secs) = parse_cutscene_str(cs).map_err(err)?;
        out.apply_cutscene(team, secs);
    }

    if let Some(train) = raw.train {
        out.train = Some(match train {
            RawTrainPos::Number(d) => {
                if !d.is_finite() || !(-65_536.0..=262_144.0).contains(&d) {
                    return Err(err(format!("train distance out of range: {d}")));
                }
                SceneTrainPosition::Distance(d)
            }
            RawTrainPos::Str(s) => parse_train_position_str(&s).map_err(err)?,
        });
    }

    if let Some(ref av) = raw.avalanche {
        out.avalanche = Some(parse_avalanche_state_str(av).map_err(err)?);
    }

    if let Some(storm) = raw.storm {
        let strength = match storm {
            RawStormVal::Bool(b) => {
                if b {
                    1.0
                } else {
                    0.0
                }
            }
            RawStormVal::Float(v) => {
                if !v.is_finite() || !(0.0..=1.0).contains(&v) {
                    return Err(err(format!("storm must be bool or 0.0..=1.0 (got {v})")));
                }
                v
            }
        };
        out.storm = Some(strength);
    }

    if let Some(fog) = raw.fog {
        out.fog = Some(match fog {
            RawFogVal::Str(s) => match s.trim().to_ascii_lowercase().as_str() {
                "default" | "auto" => SceneFogState::Default,
                "on" | "scenario" | "storm" => SceneFogState::ScenarioOn,
                "off" | "none" | "clear" => SceneFogState::Off,
                _ => {
                    return Err(err(format!(
                        "invalid fog '{s}' (expected 'default', 'on', 'off', or [near, far, density, r, g, b])"
                    )));
                }
            },
            RawFogVal::Custom(arr) => {
                if arr.iter().any(|v| !v.is_finite()) {
                    return Err(err("fog array contains non-finite values".to_owned()));
                }
                SceneFogState::Custom(arr)
            }
        });
    }

    if let Some(fire) = raw.fire {
        out.fire = Some(fire);
    }

    if let Some(countdown) = raw.countdown {
        let secs = match countdown {
            RawCountdownVal::Bool(b) => {
                if b {
                    35.0
                } else {
                    0.0
                }
            }
            RawCountdownVal::Secs(s) => {
                if !s.is_finite() || !(0.0..=3600.0).contains(&s) {
                    return Err(err(format!(
                        "countdown seconds must be in 0.0..=3600.0 (got {s})"
                    )));
                }
                s
            }
        };
        out.countdown_secs = Some(secs);
    }

    if let Some(ref span) = raw.span {
        out.span = Some(parse_span_state_str(span).map_err(err)?);
    }

    if let Some(pickup) = raw.pickup {
        out.pickup = Some(match pickup {
            RawPickupVal::Str(s) => match s.trim().to_ascii_lowercase().as_str() {
                "none" | "off" => ScenePickupState::None,
                "ready" | "desk" | "hut" => ScenePickupState::Ready,
                _ => {
                    return Err(err(format!(
                        "invalid pickup '{s}' (expected 'none', 'ready', or [x, y, z])"
                    )));
                }
            },
            RawPickupVal::Pos(p) => {
                let vec = Vec3::from_array(p);
                if !vec.is_finite() {
                    return Err(err("pickup position contains non-finite values".to_owned()));
                }
                ScenePickupState::Dropped(vec)
            }
        });
    }

    if let Some(ref w) = raw.winner {
        let lower = w.trim().to_ascii_lowercase();
        out.winner = Some(match lower.as_str() {
            "none" | "off" => None,
            "axis" => Some(SceneScenarioTeam::Axis),
            "allies" => Some(SceneScenarioTeam::Allies),
            _ => {
                return Err(err(format!(
                    "invalid winner '{w}' (expected 'none', 'axis', or 'allies')"
                )));
            }
        });
    }

    if raw.brush.len() > MAX_SCENE_BRUSH_OVERRIDES {
        return Err(err(format!(
            "too many [[brush]] overrides ({}; max {MAX_SCENE_BRUSH_OVERRIDES})",
            raw.brush.len()
        )));
    }

    for b in raw.brush {
        let target = validate_brush_target(&b.target).map_err(err)?;
        if b.pos.is_some() && b.offset.is_some() {
            return Err(err(format!(
                "brush '{target}' cannot specify both 'pos' and 'offset'"
            )));
        }
        let pos = match b.pos {
            Some(v) => {
                let vec = Vec3::from_array(v);
                if !vec.is_finite() {
                    return Err(err(format!("brush '{target}' has non-finite 'pos'")));
                }
                Some(vec)
            }
            None => None,
        };
        let offset = match b.offset {
            Some(v) => {
                let vec = Vec3::from_array(v);
                if !vec.is_finite() {
                    return Err(err(format!("brush '{target}' has non-finite 'offset'")));
                }
                Some(vec)
            }
            None => None,
        };
        let angles = match b.angles {
            Some(v) => {
                let vec = Vec3::from_array(v);
                if !vec.is_finite() {
                    return Err(err(format!("brush '{target}' has non-finite 'angles'")));
                }
                Some(vec)
            }
            None => None,
        };
        if b.visible.is_none() && pos.is_none() && offset.is_none() && angles.is_none() {
            return Err(err(format!(
                "brush '{target}' must set at least one of visible, pos, offset, or angles"
            )));
        }
        out.upsert_brush(SceneBrushOverride {
            target,
            visible: b.visible,
            pos,
            offset,
            angles,
        });
    }

    Ok(out)
}
