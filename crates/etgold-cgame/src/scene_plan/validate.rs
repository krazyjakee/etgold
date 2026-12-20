use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use glam::Vec3;

use super::state::{SceneEventState, validate_scene_state};
use super::types::{
    MAX_CVAR_NAME_LEN, MAX_CVARS_PER_SCOPE, MAX_FIXED_STEP_MS, MAX_IDENT_LEN, MAX_SCENE_FILE_BYTES,
    MAX_SCENE_FOV_DEG, MAX_SCENE_HEIGHT, MAX_SCENE_RENDERS, MAX_SCENE_SHOTS, MAX_SCENE_TIME_MS,
    MAX_SCENE_WIDTH, MAX_SETTLE_DELAY_SECS, MAX_SETTLE_FRAMES, MAX_VARIANTS_PER_SHOT,
    MIN_FIXED_STEP_MS, MIN_SCENE_FOV_DEG, MIN_SCENE_HEIGHT, MIN_SCENE_WIDTH, RawAnimRef,
    RawSceneEntity, RawSceneFile, RawTime, RawWeather, SCENE_SHOT_LOOK_DISTANCE, SceneCvarValue,
    ScenePlan, ScenePlanError, ScenePreset, SceneRenderItem, SceneSettle, SceneShot, SceneTime,
    SceneTimeMode,
};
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

/// Filesystem cvars that an untrusted scene file is forbidden from overriding (guards isolated
/// `fs_homepath` and mounted base/mod paths).
const FORBIDDEN_SCENE_CVARS: &[&str] = &[
    "fs_homepath",
    "fs_basepath",
    "fs_game",
    "fs_basegame",
    "fs_cdpath",
];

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
        let state = match raw.state {
            Some(raw_state) => validate_scene_state(raw_state, "top-level")?,
            None => SceneEventState::default(),
        };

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
            let shot_state = match raw_shot.state {
                Some(rs) => Some(validate_scene_state(rs, &shot_entities_scope)?),
                None => None,
            };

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
                state: shot_state,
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
            let effective_state = match &shot.state {
                Some(overlay) => state.merged_with(overlay),
                None => state.clone(),
            };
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
                    state: effective_state,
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
                        state: effective_state.clone(),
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
            state,
            shots,
            render_queue,
            map_order,
        })
    }
}
