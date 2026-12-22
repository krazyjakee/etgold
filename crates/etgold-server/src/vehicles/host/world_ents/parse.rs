//! Entity string parsing and sanitization for authored `.egw` world entities.

use std::collections::HashMap;

use etgold_physics::angle_vectors;
use glam::Vec3;

use crate::interest::EntityTeam;
use crate::objectives::{BspBindings, sanitize_model_path};
use crate::vehicles::{parse_entity_blocks, parse_vec3};

/// `MAX_QPATH`.
pub(super) const MAX_QPATH: usize = 64;

/// Most `target_speaker`s spawned from one map (each takes an entity slot from the shared pool).
pub(in crate::vehicles) const MAX_SPEAKERS: usize = 64;
/// Most `trigger_hurt`s parsed from one map.
pub(in crate::vehicles) const MAX_HURT_TRIGGERS: usize = 128;
/// Most `target_location`s parsed from one map.
pub(in crate::vehicles) const MAX_LOCATIONS: usize = 256;
/// Most `func_door` / `func_door_rotating` entities parsed from one map.
pub(super) const MAX_DOORS: usize = 128;
/// Most `func_explosive` entities parsed from one map.
pub(super) const MAX_EXPLOSIVES: usize = 128;
/// Most `func_static` inline brush entities parsed from one map.
pub(super) const MAX_STATIC_BRUSHES: usize = 256;
/// Most `trigger_multiple` / `trigger_once` volumes parsed from one map.
pub(super) const MAX_TRIGGER_VOLUMES: usize = 256;
/// Most `trigger_push` jump-pad / wind volumes parsed from one map.
pub(super) const MAX_PUSH_TRIGGERS: usize = 64;
/// Most `target_relay` nodes parsed from one map.
pub(super) const MAX_RELAYS: usize = 256;
/// Most `target_delay` nodes parsed from one map.
pub(super) const MAX_DELAYS: usize = 256;
/// Most `misc_commandmap_marker` entities parsed from one map (`MAX_OID_TRIGGERS`).
pub(super) const MAX_COMMANDMAP_MARKERS: usize = 18;

/// `target_speaker` spawnflags (`LOOPED_ON LOOPED_OFF GLOBAL ACTIVATOR VIS_MULTIPLE NO_PVS`).
pub(super) const SPEAKER_LOOPED_ON: i32 = 1;
pub(super) const SPEAKER_LOOPED_OFF: i32 = 2;
pub(super) const SPEAKER_GLOBAL: i32 = 4;
pub(super) const SPEAKER_ACTIVATOR: i32 = 8;
pub(super) const SPEAKER_NO_PVS: i32 = 32;

/// `trigger_hurt` spawnflags (`START_OFF - SILENT NO_PROTECTION SLOW ONCE`).
pub(super) const HURT_START_OFF: i32 = 1;
pub(super) const HURT_SILENT: i32 = 4;
pub(super) const HURT_SLOW: i32 = 16;
pub(super) const HURT_ONCE: i32 = 32;
/// `SP_trigger_hurt` default `sound`.
pub(super) const HURT_DEFAULT_SOUND: &str = "sound/player/hurt_barbwire.wav";
/// `SP_trigger_hurt`: `dmg` 0 means 5.
pub(super) const HURT_DEFAULT_DAMAGE: i32 = 5;

/// `func_door` / `func_door_rotating` spawnflags.
pub(super) const DOOR_START_OPEN: i32 = 1;
pub(super) const DOOR_ROT_REVERSE: i32 = 2;
pub(super) const DOOR_CRUSHER: i32 = 4;
pub(super) const DOOR_TOUCH: i32 = 8;
pub(super) const DOOR_NO_TOUCH: i32 = 16;
pub(super) const DOOR_TOGGLE: i32 = 32;
pub(super) const DOOR_ROT_X_AXIS: i32 = 64;
pub(super) const DOOR_ROT_Y_AXIS: i32 = 128;

/// `func_explosive` spawnflags.
pub(super) const EXPLOSIVE_START_INVIS: i32 = 1;
pub(super) const EXPLOSIVE_TANK: i32 = 64;
pub(super) const EXPLOSIVE_DYNAMITE_ONLY: i32 = 128;

/// `func_static` spawnflags.
pub(super) const STATIC_START_INVIS: i32 = 1;

/// `trigger_multiple` / `trigger_once` / `target_relay` team filter spawnflags.
pub(super) const TRIGGER_AXIS_ONLY: i32 = 1;
pub(super) const TRIGGER_ALLIED_ONLY: i32 = 2;
pub(super) const RELAY_RANDOM: i32 = 4;

/// `misc_commandmap_marker` spawnflags.
pub(super) const MARKER_START_OFF: i32 = 1;

const DEFAULT_DOOR_SPEED: f32 = 100.0;
const DEFAULT_DOOR_ROT_SPEED: f32 = 120.0;
const DEFAULT_DOOR_WAIT: f32 = 3.0;
const DEFAULT_DOOR_LIP: f32 = 8.0;
const DEFAULT_DOOR_DMG: i32 = 2;
const DEFAULT_DOOR_ROT_DISTANCE: f32 = 90.0;
const DEFAULT_EXPLOSIVE_HEALTH: i32 = 100;
const DEFAULT_EXPLOSIVE_MASS: i32 = 75;
const DEFAULT_TRIGGER_WAIT: f32 = 0.5;
const DEFAULT_PUSH_SPEED: f32 = 1_000.0;
const DEFAULT_DELAY_WAIT: f32 = 1.0;
const DEFAULT_GRAVITY: f32 = 800.0;
const MAX_JUMP_PAD_SPEED: f32 = 4_000.0;

/// `target_speaker` as authored (`SP_target_speaker`).
#[derive(Debug, Clone, PartialEq)]
pub(in crate::vehicles) struct SpeakerDef {
    pub origin: Vec3,
    pub noise: String,
    pub targetname: String,
    pub spawnflags: i32,
    /// `wait` seconds between auto-triggers (`s.frame = wait * 10`).
    pub wait_s: f32,
    /// `random` wait variance in seconds (`s.clientNum = random * 10`).
    pub random_s: f32,
    /// `radius` attenuation range (`s.dmgFlags`), `0` = default.
    pub radius: i32,
    /// `volume` (`s.onFireStart`), 1..=255.
    pub volume: i32,
}

/// `trigger_hurt` as authored (`SP_trigger_hurt`).
#[derive(Debug, Clone, PartialEq)]
pub(in crate::vehicles) struct HurtDef {
    /// Inline brush model (`*N`) holding the trigger volume.
    pub model: usize,
    pub targetname: String,
    pub damage: i32,
    pub spawnflags: i32,
    pub sound: String,
    pub fire: bool,
}

/// `target_location` (`message` + `origin`).
#[derive(Debug, Clone, PartialEq)]
pub(in crate::vehicles) struct LocationDef {
    pub origin: Vec3,
    pub name: String,
}

/// Sliding (`func_door`) vs rotating (`func_door_rotating`) door mover kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DoorKind {
    Sliding,
    Rotating,
}

/// `func_door` or `func_door_rotating` as authored (`SP_func_door` / `SP_func_door_rotating`).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct DoorDef {
    pub kind: DoorKind,
    pub model: usize,
    pub origin: Vec3,
    pub targetname: String,
    pub target: String,
    pub spawnflags: i32,
    /// Unit movement direction (`func_door`) or axis multiplier in ET `[pitch, yaw, roll]`
    /// (`func_door_rotating`).
    pub movedir: Vec3,
    /// Units/sec (`Sliding`) or degrees/sec (`Rotating`).
    pub speed: f32,
    /// Seconds to stay open (`< 0.0` = stay open / toggle).
    pub wait_s: f32,
    /// Remaining protrusion in Quake units (`Sliding` only).
    pub lip: f32,
    /// Rotation swing angle in degrees (`Rotating` only; signed for reverse).
    pub distance_deg: f32,
    /// Crush damage dealt when blocked (`0` = no damage).
    pub dmg: i32,
    /// Optional world-space dust burst when the mover reaches its second position.
    pub impact_dust: Option<Vec3>,
    /// Optional team restriction (`allowteams` or `team` `"axis"` / `"allies"`).
    pub allow_team: Option<EntityTeam>,
    /// Key-locked (`key == -1`, `key > 0`, or `locked == 1`): only openable via trigger graph.
    pub locked: bool,
    /// Optional door-group link name (`team` when not `"axis"` / `"allies"`).
    pub group: String,
}

/// `func_explosive` as authored (`SP_func_explosive`).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct ExplosiveDef {
    pub model: usize,
    pub origin: Vec3,
    pub targetname: String,
    pub target: String,
    pub spawnflags: i32,
    /// Hit points (`0` = dynamite / satchel only).
    pub health: i32,
    /// Optional splash damage dealt when destroyed (`0` = none).
    pub splash_dmg: i32,
    /// Optional splash radius when `splash_dmg > 0`.
    pub splash_radius: f32,
    /// Debris weight (`mass`, default `75`).
    pub mass: i32,
}

/// `func_static` inline brush model (`*N`) rendered and collided as a stationary `ET_MOVER`.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct StaticBrushDef {
    pub gate: Option<crate::objectives::ConstructionGate>,
    pub model: usize,
    pub origin: Vec3,
    pub targetname: String,
    pub spawnflags: i32,
}

/// A server-managed game model, optionally tied to an objective stage.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct GameModel {
    pub gate: Option<crate::objectives::ConstructionGate>,
    pub path: String,
    pub skin: Option<String>,
    pub origin: Vec3,
    pub angles: Vec3,
    pub scale: Vec3,
    pub frames: i32,
}

/// `trigger_multiple` or `trigger_once` volume.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct TriggerVolumeDef {
    pub model: usize,
    pub targetname: String,
    pub target: String,
    pub wait_s: f32,
    pub random_s: f32,
    pub spawnflags: i32,
    pub once: bool,
}

/// `trigger_push` jump-pad or directional wind volume.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct PushTriggerDef {
    pub model: usize,
    pub targetname: String,
    /// Resolved target destination point if found during parsing.
    pub target_origin: Option<Vec3>,
    /// Fallback push velocity when no target destination exists.
    pub fallback_velocity: Vec3,
    pub spawnflags: i32,
}

/// `target_relay` trigger-graph fanout / team-filter node.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct RelayDef {
    pub targetname: String,
    pub target: String,
    pub spawnflags: i32,
}

/// `target_delay` timed trigger-graph node.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct DelayDef {
    pub targetname: String,
    pub target: String,
    pub wait_s: f32,
    pub random_s: f32,
}

/// `misc_commandmap_marker` command-map label / OID marker.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct CommandMapMarkerDef {
    pub origin: Vec3,
    pub targetname: String,
    pub name: String,
    pub spawnflags: i32,
    pub team: EntityTeam,
    pub custom_image_axis: Option<String>,
    pub custom_image_allies: Option<String>,
}

/// Every supported world entity parsed from one entity string.
#[derive(Debug, Clone, Default, PartialEq)]
pub(in crate::vehicles) struct ParsedWorldEnts {
    pub speakers: Vec<SpeakerDef>,
    pub hurts: Vec<HurtDef>,
    pub locations: Vec<LocationDef>,
    pub(super) doors: Vec<DoorDef>,
    pub(super) explosives: Vec<ExplosiveDef>,
    pub(super) statics: Vec<StaticBrushDef>,
    pub(super) models: Vec<GameModel>,
    pub(super) triggers: Vec<TriggerVolumeDef>,
    pub(super) pushers: Vec<PushTriggerDef>,
    pub(super) relays: Vec<RelayDef>,
    pub(super) delays: Vec<DelayDef>,
    pub(super) markers: Vec<CommandMapMarkerDef>,
}

fn int_key(ent: &HashMap<String, String>, key: &str, default: i32) -> i32 {
    ent.get(key)
        .map(|v| v.trim())
        .and_then(|v| {
            v.parse::<i32>().ok().or_else(|| {
                v.parse::<f32>()
                    .ok()
                    .filter(|f| f.is_finite())
                    .map(|f| f.clamp(i32::MIN as f32, i32::MAX as f32) as i32)
            })
        })
        .unwrap_or(default)
}

fn float_key_opt(ent: &HashMap<String, String>, key: &str) -> Option<f32> {
    ent.get(key)
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|f| f.is_finite())
}

fn float_key(ent: &HashMap<String, String>, key: &str) -> f32 {
    float_key_opt(ent, key).unwrap_or(0.0)
}

fn target_key(ent: &HashMap<String, String>, key: &str) -> String {
    ent.get(key).map_or(String::new(), |v| v.trim().to_owned())
}

fn parse_inline_model(ent: &HashMap<String, String>, num_inline_models: usize) -> Option<usize> {
    ent.get("model")
        .and_then(|m| m.trim().strip_prefix('*'))
        .and_then(|n| n.parse::<usize>().ok())
        .filter(|&n| n > 0 && n < num_inline_models)
}

fn parse_origin_or_zero(ent: &HashMap<String, String>) -> Vec3 {
    ent.get("origin")
        .and_then(|o| parse_vec3(o))
        .filter(|o| o.is_finite())
        .unwrap_or(Vec3::ZERO)
}

/// A `MAX_QPATH` sound/shader path that is safe inside a configstring, or `None`.
pub(super) fn sanitize_sound_path(raw: &str) -> Option<String> {
    let path = raw.trim();
    if path.is_empty() || path.chars().any(|c| c == '"' || c.is_control()) {
        return None;
    }
    let mut end = path.len().min(MAX_QPATH - 1);
    while !path.is_char_boundary(end) {
        end -= 1;
    }
    Some(path[..end].to_owned())
}

/// Sanitize a command-map label for Q3 info-string (`CS_OID_DATA` / `CS_OID_TRIGGERS`) safety.
pub(super) fn sanitize_oid_label(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|&c| !matches!(c, '\\' | '"' | ';') && !c.is_control())
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut end = trimmed.len().min(MAX_QPATH - 1);
    while !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    Some(trimmed[..end].to_owned())
}

/// `G_SetMovedir`: convert Q3 `angle` (`-1` = up, `-2` = down) or `angles` into a unit direction.
pub(super) fn compute_movedir(angle: Option<f32>, angles: Option<Vec3>) -> Vec3 {
    if let Some(a) = angle {
        if (a - (-1.0)).abs() < 1e-3 {
            return Vec3::Z;
        }
        if (a - (-2.0)).abs() < 1e-3 {
            return Vec3::NEG_Z;
        }
    }
    if let Some(ang) = angles
        && ang.is_finite()
    {
        let (fwd, _, _) = angle_vectors(ang);
        let dir = fwd.normalize_or_zero();
        if dir != Vec3::ZERO {
            return dir;
        }
    }
    if let Some(a) = angle
        && a.is_finite()
    {
        let (fwd, _, _) = angle_vectors(Vec3::new(0.0, a, 0.0));
        let dir = fwd.normalize_or_zero();
        if dir != Vec3::ZERO {
            return dir;
        }
    }
    Vec3::X
}

/// `AimAtTarget` ballistic jump-pad launch velocity from `start` to `dest` under `gravity`.
pub(super) fn compute_jump_pad_velocity(start: Vec3, dest: Vec3, gravity: f32) -> Vec3 {
    if !start.is_finite() || !dest.is_finite() {
        return Vec3::new(0.0, 0.0, DEFAULT_PUSH_SPEED);
    }
    let g = if gravity.is_finite() && gravity > 1.0 {
        gravity
    } else {
        DEFAULT_GRAVITY
    };
    let height = (dest.z - start.z).max(16.0);
    let time = (height / (0.5 * g)).sqrt().max(0.1);
    let vel = Vec3::new(
        (dest.x - start.x) / time,
        (dest.y - start.y) / time,
        time * g,
    );
    let len = vel.length();
    if !vel.is_finite() || len <= 1e-3 {
        Vec3::new(0.0, 0.0, DEFAULT_PUSH_SPEED)
    } else if len > MAX_JUMP_PAD_SPEED {
        vel * (MAX_JUMP_PAD_SPEED / len)
    } else {
        vel
    }
}

fn parse_allow_team(raw: Option<&str>) -> Option<EntityTeam> {
    let text = raw?.trim();
    if text.is_empty() {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    let has_axis = lower.contains("axis") || lower == "red" || lower == "1";
    let has_allies = lower.contains("allies") || lower == "blue" || lower == "2";
    match (has_axis, has_allies) {
        (true, false) => Some(EntityTeam::Axis),
        (false, true) => Some(EntityTeam::Allies),
        _ => None,
    }
}

fn parse_marker_team(ent: &HashMap<String, String>) -> EntityTeam {
    if let Some(team) = parse_allow_team(ent.get("team").map(String::as_str)) {
        return team;
    }
    let sf = int_key(ent, "spawnflags", 0);
    // Support OID-style team bits (2 = axis, 4 = allies) if provided without `team`.
    match (sf & 2 != 0, sf & 4 != 0) {
        (true, false) => EntityTeam::Axis,
        (false, true) => EntityTeam::Allies,
        _ => EntityTeam::Neutral,
    }
}

/// Parse every supported authored world entity in `entity_string`.
/// `num_inline_models` counts `*0` (worldspawn) too; brush entities whose `model` is not a valid
/// inline model are dropped like ET's `InitTrigger` / `SP_func_door` on a modelless entity.
pub(in crate::vehicles) fn parse_world_entities(
    entity_string: &str,
    num_inline_models: usize,
    bsp: &BspBindings,
) -> ParsedWorldEnts {
    let blocks = parse_entity_blocks(entity_string);

    // First pass: collect named `target_position` / `info_notnull` origins for `trigger_push`.
    let mut target_positions: HashMap<String, Vec3> = HashMap::new();
    for ent in &blocks {
        let Some(classname) = ent.get("classname").map(|c| c.trim().to_ascii_lowercase()) else {
            continue;
        };
        if matches!(
            classname.as_str(),
            "target_position" | "info_notnull" | "info_null"
        ) && let Some(origin) = ent
            .get("origin")
            .and_then(|o| parse_vec3(o))
            .filter(|o| o.is_finite())
        {
            let name = target_key(ent, "targetname").to_ascii_lowercase();
            if !name.is_empty() {
                target_positions.entry(name).or_insert(origin);
            }
        }
    }

    let mut out = ParsedWorldEnts::default();
    for ent in &blocks {
        let Some(classname) = ent.get("classname").map(|c| c.trim().to_ascii_lowercase()) else {
            continue;
        };
        if ent
            .get("scriptname")
            .is_some_and(|n| bsp.removed.contains(&n.to_ascii_lowercase()))
        {
            continue;
        }
        match classname.as_str() {
            "target_speaker" => {
                if out.speakers.len() >= MAX_SPEAKERS {
                    tracing::warn!("too many target_speakers; extra ones ignored");
                    continue;
                }
                let Some(origin) = ent
                    .get("origin")
                    .and_then(|o| parse_vec3(o))
                    .filter(|o| o.is_finite())
                else {
                    tracing::warn!("target_speaker without a valid origin ignored");
                    continue;
                };
                let Some(noise) = ent.get("noise").and_then(|n| sanitize_sound_path(n)) else {
                    tracing::warn!(?origin, "target_speaker without a noise key ignored");
                    continue;
                };
                let mut spawnflags = int_key(ent, "spawnflags", 0);
                if noise.starts_with('*') {
                    spawnflags |= SPEAKER_ACTIVATOR;
                }
                let volume = int_key(ent, "volume", 255).clamp(0, 255);
                out.speakers.push(SpeakerDef {
                    origin,
                    noise,
                    targetname: target_key(ent, "targetname"),
                    spawnflags,
                    wait_s: float_key(ent, "wait"),
                    random_s: float_key(ent, "random"),
                    radius: float_key(ent, "radius").clamp(0.0, 65_535.0) as i32,
                    volume: if volume == 0 { 255 } else { volume },
                });
            }
            "trigger_hurt" => {
                if out.hurts.len() >= MAX_HURT_TRIGGERS {
                    tracing::warn!("too many trigger_hurts; extra ones ignored");
                    continue;
                }
                let Some(model) = parse_inline_model(ent, num_inline_models) else {
                    tracing::warn!("trigger_hurt without a brush model ignored");
                    continue;
                };
                let damage = int_key(ent, "dmg", 0);
                let targetname = target_key(ent, "targetname");
                // Previously shipped Dublon packs predate the effect key.
                let fire = ent.get("effect").map_or_else(
                    || targetname.eq_ignore_ascii_case("ev1_oil_fire"),
                    |value| value.trim().eq_ignore_ascii_case("fire"),
                );
                let sound = ent
                    .get("sound")
                    .and_then(|s| sanitize_sound_path(s))
                    .unwrap_or_else(|| HURT_DEFAULT_SOUND.to_owned());
                out.hurts.push(HurtDef {
                    model,
                    targetname,
                    fire,
                    damage: if damage == 0 {
                        HURT_DEFAULT_DAMAGE
                    } else {
                        damage
                    },
                    spawnflags: int_key(ent, "spawnflags", 0),
                    sound,
                });
            }
            "target_location" => {
                if out.locations.len() >= MAX_LOCATIONS {
                    continue;
                }
                let name = ent.get("message").map_or("", |m| m.trim());
                if let Some(origin) = ent.get("origin").and_then(|o| parse_vec3(o))
                    && origin.is_finite()
                    && !name.is_empty()
                {
                    out.locations.push(LocationDef {
                        origin,
                        name: name.to_owned(),
                    });
                }
            }
            "func_door" | "func_door_rotating" => {
                if out.doors.len() >= MAX_DOORS {
                    tracing::warn!("too many func_door entities; extra ones ignored");
                    continue;
                }
                let Some(model) = parse_inline_model(ent, num_inline_models) else {
                    tracing::warn!(%classname, "door without a valid inline model ignored");
                    continue;
                };
                let kind = if classname == "func_door_rotating" {
                    DoorKind::Rotating
                } else {
                    DoorKind::Sliding
                };
                let spawnflags = int_key(ent, "spawnflags", 0);
                let angle_opt = float_key_opt(ent, "angle");
                let angles_opt = ent
                    .get("angles")
                    .and_then(|v| parse_vec3(v))
                    .filter(|v| v.is_finite());

                let (movedir, speed, distance_deg) = match kind {
                    DoorKind::Sliding => {
                        let dir = compute_movedir(angle_opt, angles_opt);
                        let spd = float_key_opt(ent, "speed")
                            .filter(|&v| v > 0.0)
                            .unwrap_or(DEFAULT_DOOR_SPEED);
                        (dir, spd, 0.0)
                    }
                    DoorKind::Rotating => {
                        let axis = if spawnflags & DOOR_ROT_X_AXIS != 0 {
                            Vec3::new(0.0, 0.0, 1.0)
                        } else if spawnflags & DOOR_ROT_Y_AXIS != 0 {
                            Vec3::new(1.0, 0.0, 0.0)
                        } else {
                            Vec3::new(0.0, 1.0, 0.0)
                        };
                        let raw_dist = float_key_opt(ent, "distance")
                            .filter(|&v| v.abs() > 1e-3)
                            .or_else(|| angle_opt.filter(|&v| v.abs() > 1e-3))
                            .unwrap_or(DEFAULT_DOOR_ROT_DISTANCE);
                        let dist = if spawnflags & DOOR_ROT_REVERSE != 0 {
                            -raw_dist
                        } else {
                            raw_dist
                        };
                        let spd = float_key_opt(ent, "speed")
                            .filter(|&v| v > 0.0)
                            .unwrap_or(DEFAULT_DOOR_ROT_SPEED);
                        (axis, spd, dist)
                    }
                };

                let wait_s = float_key_opt(ent, "wait").unwrap_or(DEFAULT_DOOR_WAIT);
                let lip = float_key_opt(ent, "lip").unwrap_or(DEFAULT_DOOR_LIP);
                let dmg = int_key(ent, "dmg", DEFAULT_DOOR_DMG).max(0);
                let allow_team = parse_allow_team(ent.get("allowteams").map(String::as_str))
                    .or_else(|| parse_allow_team(ent.get("team").map(String::as_str)));
                let raw_team = target_key(ent, "team");
                let group = if parse_allow_team(Some(&raw_team)).is_some() {
                    String::new()
                } else {
                    raw_team
                };
                let key_val = int_key(ent, "key", 0);
                let locked = key_val != 0 || int_key(ent, "locked", 0) != 0;

                out.doors.push(DoorDef {
                    kind,
                    model,
                    origin: parse_origin_or_zero(ent),
                    targetname: target_key(ent, "targetname"),
                    target: target_key(ent, "target"),
                    spawnflags,
                    movedir,
                    speed,
                    wait_s,
                    lip,
                    distance_deg,
                    dmg,
                    impact_dust: ent
                        .get("impact_dust")
                        .and_then(|v| parse_vec3(v))
                        .filter(|v| v.is_finite()),
                    allow_team,
                    locked,
                    group,
                });
            }
            "func_explosive" => {
                if out.explosives.len() >= MAX_EXPLOSIVES {
                    tracing::warn!("too many func_explosive entities; extra ones ignored");
                    continue;
                }
                let Some(model) = parse_inline_model(ent, num_inline_models) else {
                    tracing::warn!("func_explosive without a valid inline model ignored");
                    continue;
                };
                let health = int_key(ent, "health", DEFAULT_EXPLOSIVE_HEALTH).max(0);
                let splash_dmg = int_key(ent, "dmg", 0).max(0);
                let splash_radius = float_key_opt(ent, "radius")
                    .filter(|&r| r > 0.0)
                    .unwrap_or(128.0);
                let mass = int_key(ent, "mass", DEFAULT_EXPLOSIVE_MASS).max(1);
                out.explosives.push(ExplosiveDef {
                    model,
                    origin: parse_origin_or_zero(ent),
                    targetname: target_key(ent, "targetname"),
                    target: target_key(ent, "target"),
                    spawnflags: int_key(ent, "spawnflags", 0),
                    health,
                    splash_dmg,
                    splash_radius,
                    mass,
                });
            }
            "misc_gamemodel" if out.models.len() < 128 => {
                let target = target_key(ent, "targetname").to_ascii_lowercase();
                let gate = bsp.visibility.get(&target);
                if gate.is_none() && !bsp.fixed_models.contains(&target) {
                    continue;
                }
                let Some(origin) = ent
                    .get("origin")
                    .and_then(|s| parse_vec3(s))
                    .filter(|p| p.is_finite())
                else {
                    continue;
                };
                let path = sanitize_model_path(ent.get("model"), &target, "model");
                if path.is_empty() {
                    continue;
                }
                let angles = ent
                    .get("angles")
                    .and_then(|s| parse_vec3(s))
                    .filter(|p| p.is_finite())
                    .unwrap_or_else(|| Vec3::Y * float_key(ent, "angle"));
                let scale = ent
                    .get("modelscale_vec")
                    .and_then(|s| parse_vec3(s))
                    .filter(|p| p.is_finite())
                    .unwrap_or_else(|| Vec3::splat(float_key_opt(ent, "modelscale").unwrap_or(1.0)))
                    .clamp(Vec3::splat(0.01), Vec3::splat(64.));
                let skin = ent
                    .get("skin")
                    .filter(|s| {
                        s.len() < MAX_QPATH
                            && s.starts_with("models/")
                            && s.ends_with(".skin")
                            && !s.contains("..")
                            && !s.contains(['\\', '"', ';'])
                            && !s.chars().any(char::is_control)
                    })
                    .cloned();
                out.models.push(GameModel {
                    gate: gate.cloned(),
                    path,
                    skin,
                    origin,
                    angles,
                    scale,
                    frames: int_key(ent, "frames", 0).clamp(0, 1023),
                });
            }
            "func_static" | "script_mover" | "func_constructible" | "misc_constructiblemarker" => {
                if out.statics.len() >= MAX_STATIC_BRUSHES {
                    continue;
                }
                let Some(model) = parse_inline_model(ent, num_inline_models) else {
                    continue;
                };
                let targetname = target_key(ent, "targetname");
                let key = targetname.to_ascii_lowercase();
                let gate = match classname.as_str() {
                    "func_constructible" => {
                        let Some(id) = bsp.constructibles.get(&model) else {
                            continue;
                        };
                        Some(crate::objectives::ConstructionGate::new(id.clone(), true))
                    }
                    "misc_constructiblemarker" if !bsp.visibility.contains_key(&key) => continue,
                    "script_mover" if !bsp.stationary_movers.contains(&model) => continue,
                    _ => bsp.visibility.get(&key).cloned(),
                };
                let mut spawnflags = int_key(ent, "spawnflags", 0);
                if bsp.initially_hidden.contains(&key) {
                    spawnflags |= STATIC_START_INVIS;
                }
                out.statics.push(StaticBrushDef {
                    model,
                    origin: parse_origin_or_zero(ent),
                    targetname,
                    spawnflags,
                    gate,
                });
            }
            "trigger_multiple" | "trigger_once" => {
                if out.triggers.len() >= MAX_TRIGGER_VOLUMES {
                    tracing::warn!("too many trigger volumes; extra ones ignored");
                    continue;
                }
                let Some(model) = parse_inline_model(ent, num_inline_models) else {
                    tracing::warn!(%classname, "trigger without a valid inline model ignored");
                    continue;
                };
                let once = classname == "trigger_once";
                let wait_s = if once {
                    -1.0
                } else {
                    float_key_opt(ent, "wait").unwrap_or(DEFAULT_TRIGGER_WAIT)
                };
                out.triggers.push(TriggerVolumeDef {
                    model,
                    targetname: target_key(ent, "targetname"),
                    target: target_key(ent, "target"),
                    wait_s,
                    random_s: float_key(ent, "random").max(0.0),
                    spawnflags: int_key(ent, "spawnflags", 0),
                    once,
                });
            }
            "trigger_push" => {
                if out.pushers.len() >= MAX_PUSH_TRIGGERS {
                    tracing::warn!("too many trigger_push volumes; extra ones ignored");
                    continue;
                }
                let Some(model) = parse_inline_model(ent, num_inline_models) else {
                    tracing::warn!("trigger_push without a valid inline model ignored");
                    continue;
                };
                let target = target_key(ent, "target");
                let target_origin = (!target.is_empty())
                    .then(|| target_positions.get(&target.to_ascii_lowercase()).copied())
                    .flatten();
                let dir = compute_movedir(
                    float_key_opt(ent, "angle"),
                    ent.get("angles")
                        .and_then(|v| parse_vec3(v))
                        .filter(|v| v.is_finite()),
                );
                let speed = float_key_opt(ent, "speed")
                    .filter(|&v| v > 0.0)
                    .unwrap_or(DEFAULT_PUSH_SPEED)
                    .min(MAX_JUMP_PAD_SPEED);
                out.pushers.push(PushTriggerDef {
                    model,
                    targetname: target_key(ent, "targetname"),
                    target_origin,
                    fallback_velocity: dir * speed,
                    spawnflags: int_key(ent, "spawnflags", 0),
                });
            }
            "target_relay" => {
                if out.relays.len() >= MAX_RELAYS {
                    continue;
                }
                let targetname = target_key(ent, "targetname");
                let target = target_key(ent, "target");
                if targetname.is_empty() || target.is_empty() {
                    continue;
                }
                out.relays.push(RelayDef {
                    targetname,
                    target,
                    spawnflags: int_key(ent, "spawnflags", 0),
                });
            }
            "target_delay" => {
                if out.delays.len() >= MAX_DELAYS {
                    continue;
                }
                let targetname = target_key(ent, "targetname");
                let target = target_key(ent, "target");
                if targetname.is_empty() || target.is_empty() {
                    continue;
                }
                let wait_s = float_key_opt(ent, "wait")
                    .or_else(|| float_key_opt(ent, "delay"))
                    .unwrap_or(DEFAULT_DELAY_WAIT)
                    .max(0.0);
                out.delays.push(DelayDef {
                    targetname,
                    target,
                    wait_s,
                    random_s: float_key(ent, "random").max(0.0),
                });
            }
            "misc_commandmap_marker" => {
                if out.markers.len() >= MAX_COMMANDMAP_MARKERS {
                    continue;
                }
                let Some(origin) = ent
                    .get("origin")
                    .and_then(|o| parse_vec3(o))
                    .filter(|o| o.is_finite())
                else {
                    tracing::warn!("misc_commandmap_marker without a valid origin ignored");
                    continue;
                };
                let raw_name = ent
                    .get("message")
                    .or_else(|| ent.get("track"))
                    .or_else(|| ent.get("shortname"))
                    .or_else(|| ent.get("targetname"))
                    .map(String::as_str)
                    .unwrap_or("");
                let Some(name) = sanitize_oid_label(raw_name) else {
                    tracing::warn!(?origin, "misc_commandmap_marker without a label ignored");
                    continue;
                };
                let shared_img = ent.get("customimage").and_then(|s| sanitize_sound_path(s));
                let custom_image_axis = ent
                    .get("customaxisimage")
                    .and_then(|s| sanitize_sound_path(s))
                    .or_else(|| shared_img.clone());
                let custom_image_allies = ent
                    .get("customalliesimage")
                    .and_then(|s| sanitize_sound_path(s))
                    .or(shared_img);
                out.markers.push(CommandMapMarkerDef {
                    origin,
                    targetname: target_key(ent, "targetname"),
                    name,
                    spawnflags: int_key(ent, "spawnflags", 0),
                    team: parse_marker_team(ent),
                    custom_image_axis,
                    custom_image_allies,
                });
            }
            _ => {}
        }
    }
    out
}
