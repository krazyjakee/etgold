use bevy::prelude::*;
use etgold_bsp::{BspEntity, BspMap};

/// A static `misc_gamemodel` parsed from the BSP entity lump.
#[derive(Debug, Clone, PartialEq)]
pub struct MiscGameModelSpawn {
    /// Model path (`.md3`, `.mdc` fallback by magic).
    pub model: String,
    /// Optional `.skin` path from the entity's `"skin"` key.
    pub skin: Option<String>,
    /// Origin (ET Z-up).
    pub origin: glam::Vec3,
    /// `angles` or `(0, angle, 0)`.
    pub angles: glam::Vec3,
    /// `modelscale_vec` or uniform `modelscale`.
    pub scale: glam::Vec3,
}

/// Stock mounted MG42 model used when `misc_mg42` specifies no explicit `model` key.
pub(super) const DEFAULT_MG42_MODEL: &str = "models/mapobjects/weapons_sd/mg42_b.md3";

/// `SP_script_mover` spawnflag bit 0 (`TRIGGERSPAWN`): mover starts hidden until triggered.
const SCRIPT_MOVER_TRIGGER_SPAWN: u32 = 1;

/// Controls whether offline `--map` viewer spawns initial-state previews of server-managed BSP
/// props (`misc_gamemodel` with `targetname`/`scriptname`/`spawnflags`, `script_mover` `model2`,
/// `props_decoration` `model2`, `misc_mg42`). Live server connections and demo playback always
/// disable and despawn these previews so snapshots never duplicate them.
#[derive(Resource, Debug, Clone, Copy, PartialEq, Eq)]
pub struct OfflineScriptedPreviewConfig {
    /// Spawn initial-state scripted entity previews when offline (default: `true`).
    pub enabled: bool,
}

impl Default for OfflineScriptedPreviewConfig {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Marker for offline-only initial-state previews of server-managed BSP props.
/// Never spawned during live server or demo sessions, and despawned automatically if a live
/// session or demo starts.
#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub struct OfflineScriptedPreview;

fn entity_scale(ent: &BspEntity) -> glam::Vec3 {
    ent.get_vec3("modelscale_vec")
        .or_else(|| ent.get_f32("modelscale").map(glam::Vec3::splat))
        .unwrap_or(glam::Vec3::ONE)
}

fn non_inline_model(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|m| !m.is_empty() && !m.starts_with('*'))
        .map(str::to_owned)
}

/// `SP_misc_gamemodel`: entities with `targetname`, `scriptname` or `spawnflags` are left to the
/// server (they arrive as `ET_GAMEMODEL`); everything else is drawn client-side.
#[must_use]
pub(super) fn misc_gamemodel_from_entity(ent: &BspEntity) -> Option<MiscGameModelSpawn> {
    if !ent
        .classname()
        .is_some_and(|c| c.eq_ignore_ascii_case("misc_gamemodel"))
    {
        return None;
    }
    if ["targetname", "scriptname", "spawnflags"]
        .iter()
        .any(|k| ent.get(k).is_some())
    {
        return None;
    }
    let model = ent.get("model").filter(|m| !m.is_empty())?.to_owned();
    let skin = ent.get("skin").filter(|s| !s.is_empty()).map(str::to_owned);
    Some(MiscGameModelSpawn {
        model,
        skin,
        origin: ent.origin().unwrap_or(glam::Vec3::ZERO),
        angles: ent.angles().unwrap_or(glam::Vec3::ZERO),
        scale: entity_scale(ent),
    })
}

/// All client-side `misc_gamemodel`s of a map.
#[must_use]
pub fn extract_misc_gamemodels(bsp: &BspMap) -> Vec<MiscGameModelSpawn> {
    bsp.entities
        .iter()
        .filter_map(misc_gamemodel_from_entity)
        .collect()
}

/// Extracts an offline-only initial-state preview for server-managed BSP prop entities that
/// normally arrive via server snapshots (`ET_GAMEMODEL`, `script_mover` `model2`,
/// `props_decoration` `model2`, `misc_mg42`). Strictly disjoint from
/// [`misc_gamemodel_from_entity`] so static client-side props are never duplicated.
#[must_use]
pub(super) fn offline_scripted_preview_from_entity(ent: &BspEntity) -> Option<MiscGameModelSpawn> {
    offline_scripted_preview_from_entity_inner(ent, true)
}

/// Stock health/ammo supply stand models shown for `misc_cabinet_*` in offline Explore Map mode.
const DEFAULT_CABINET_HEALTH_MODEL: &str = "models/mapobjects/supplystands/stand_health.md3";
const DEFAULT_CABINET_AMMO_MODEL: &str = "models/mapobjects/supplystands/stand_ammo.md3";

fn offline_capture_flag_model(ent: &BspEntity) -> Option<String> {
    let raw_team = ent
        .get("initial_team")
        .or_else(|| ent.get("team"))
        .map(str::trim)
        .unwrap_or("");
    let spawnflags = ent
        .get("spawnflags")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    let key = if raw_team.eq_ignore_ascii_case("allies")
        || raw_team.eq_ignore_ascii_case("blue")
        || raw_team == "2"
        || (raw_team.is_empty() && (spawnflags & 2) != 0)
    {
        "model_allies"
    } else if raw_team.eq_ignore_ascii_case("neutral")
        || raw_team.eq_ignore_ascii_case("none")
        || raw_team == "0"
    {
        "model_neutral"
    } else {
        "model_axis"
    };
    non_inline_model(ent.get(key))
        .or_else(|| non_inline_model(ent.get("model_axis")))
        .or_else(|| non_inline_model(ent.get("model_allies")))
        .or_else(|| non_inline_model(ent.get("model_neutral")))
}

fn offline_scripted_preview_from_entity_inner(
    ent: &BspEntity,
    respect_trigger_spawn: bool,
) -> Option<MiscGameModelSpawn> {
    let class = ent.classname()?;
    let model = if class.eq_ignore_ascii_case("misc_gamemodel") {
        let is_server_managed = ["targetname", "scriptname", "spawnflags"]
            .iter()
            .any(|k| ent.get(k).is_some());
        if !is_server_managed {
            return None;
        }
        non_inline_model(ent.get("model"))?
    } else if class.eq_ignore_ascii_case("script_mover") {
        if respect_trigger_spawn {
            let spawnflags = ent
                .get("spawnflags")
                .and_then(|s| s.trim().parse::<u32>().ok())
                .unwrap_or(0);
            if spawnflags & SCRIPT_MOVER_TRIGGER_SPAWN != 0 {
                return None;
            }
        }
        non_inline_model(ent.get("model2"))?
    } else if class.eq_ignore_ascii_case("props_decoration") {
        non_inline_model(ent.get("model2"))?
    } else if class.eq_ignore_ascii_case("misc_mg42") {
        non_inline_model(ent.get("model")).unwrap_or_else(|| DEFAULT_MG42_MODEL.to_owned())
    } else if class.eq_ignore_ascii_case("egw_objective") {
        // Show each objective in its starting match state (`model_unbuilt` for constructibles,
        // `model_built` for destructibles) so Explore Map mirrors live match start.
        let is_constructible = ent
            .get("kind")
            .is_some_and(|k| k.trim().eq_ignore_ascii_case("constructible"));
        let key = if is_constructible {
            "model_unbuilt"
        } else {
            "model_built"
        };
        non_inline_model(ent.get(key))?
    } else if class.eq_ignore_ascii_case("egw_capture_flag")
        || class.eq_ignore_ascii_case("team_WOLF_checkpoint")
    {
        offline_capture_flag_model(ent)?
    } else if class.eq_ignore_ascii_case("egw_carryable") {
        non_inline_model(ent.get("model"))?
    } else if class.eq_ignore_ascii_case("misc_cabinet_health") {
        if ent.get("static_stand").is_some_and(|s| s.trim() == "1") {
            return None;
        }
        DEFAULT_CABINET_HEALTH_MODEL.to_owned()
    } else if class.eq_ignore_ascii_case("misc_cabinet_supply") {
        if ent.get("static_stand").is_some_and(|s| s.trim() == "1") {
            return None;
        }
        DEFAULT_CABINET_AMMO_MODEL.to_owned()
    } else {
        return None;
    };
    let skin = ent.get("skin").filter(|s| !s.is_empty()).map(str::to_owned);
    let mut origin = ent.origin().unwrap_or(glam::Vec3::ZERO);
    // `mg42_spawn` mounts the gun barrel model 24 u above the map `misc_mg42` origin.
    if class.eq_ignore_ascii_case("misc_mg42")
        && model.eq_ignore_ascii_case("models/multiplayer/mg42/mg42.md3")
    {
        origin.z += 24.0;
    }
    Some(MiscGameModelSpawn {
        model,
        skin,
        origin,
        angles: ent.angles().unwrap_or(glam::Vec3::ZERO),
        scale: entity_scale(ent),
    })
}

/// All offline-only scripted prop previews of a map.
#[must_use]
pub(super) fn extract_offline_scripted_preview_models(bsp: &BspMap) -> Vec<MiscGameModelSpawn> {
    bsp.entities
        .iter()
        .filter_map(offline_scripted_preview_from_entity)
        .collect()
}

/// All offline-only scripted prop previews of a map with resolved initial-state positions,
/// rotations, tag attachments, and visibility from BSP spawnflags and `maps/<map>.script`.
#[must_use]
pub(super) fn extract_offline_scripted_preview_models_with_state(
    bsp: &BspMap,
    initial_state: &crate::render::map_script::MapScriptInitialState,
) -> Vec<MiscGameModelSpawn> {
    bsp.entities
        .iter()
        .enumerate()
        .filter_map(|(idx, ent)| {
            let mut spawn = offline_scripted_preview_from_entity_inner(ent, false)?;
            if let Some(resolved) = initial_state.entity(idx) {
                if !resolved.visible {
                    return None;
                }
                // Preserve the model offset when applying the scripted entity pose.
                let offset = spawn.origin - ent.origin().unwrap_or(glam::Vec3::ZERO);
                spawn.origin = resolved.origin + offset;
                spawn.angles = resolved.angles;
            }
            Some(spawn)
        })
        .collect()
}

/// An offline-only initial-state preview of a `misc_beam` (`ET_BEAM_2`, e.g. `railgun`'s crane
/// cables connecting `crane` -> `crane_hook` and `crane2` -> `crane2_hook`).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct OfflineBeamPreview {
    /// Start point in ET Z-up world space (resolved from `message`, falling back to `origin`).
    pub start: glam::Vec3,
    /// End point in ET Z-up world space (resolved from `target`).
    pub end: glam::Vec3,
    /// Beam shader name (`shader` key, leading `*` stripped).
    pub shader: String,
}

fn resolve_beam_endpoint(
    entities: &[BspEntity],
    initial_state: Option<&crate::render::map_script::MapScriptInitialState>,
    targetname: &str,
) -> Option<glam::Vec3> {
    let targetname = targetname.trim();
    if targetname.is_empty() {
        return None;
    }
    let (idx, target) = entities.iter().enumerate().find(|(_, e)| {
        e.get("targetname")
            .is_some_and(|t| t.trim().eq_ignore_ascii_case(targetname))
    })?;
    if let Some(resolved) = initial_state.and_then(|s| s.entity(idx)) {
        if !resolved.visible {
            return None;
        }
        return resolved.origin.is_finite().then_some(resolved.origin);
    }
    target.origin().filter(|o| o.is_finite())
}

/// Extracts offline-only initial-state `misc_beam` (`ET_BEAM_2`) previews from `entities`,
/// applying resolved initial-state positions and visibility from `initial_state` when available.
#[must_use]
pub(super) fn extract_offline_preview_beams_from_entities(
    entities: &[BspEntity],
    initial_state: Option<&crate::render::map_script::MapScriptInitialState>,
) -> Vec<OfflineBeamPreview> {
    let mut beams = Vec::new();
    for ent in entities {
        if !ent
            .classname()
            .is_some_and(|c| c.eq_ignore_ascii_case("misc_beam"))
        {
            continue;
        }
        let Some(shader) = ent
            .get("shader")
            .map(|s| s.trim().strip_prefix('*').unwrap_or(s.trim()).trim())
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let Some(end) = ent
            .get("target")
            .and_then(|name| resolve_beam_endpoint(entities, initial_state, name))
        else {
            continue;
        };
        let start = match ent.get("message").map(str::trim).filter(|m| !m.is_empty()) {
            Some(msg) => {
                let Some(pos) = resolve_beam_endpoint(entities, initial_state, msg) else {
                    continue;
                };
                pos
            }
            None => {
                let Some(origin) = ent.origin().filter(|o| o.is_finite()) else {
                    continue;
                };
                origin
            }
        };
        if start.distance(end) < 0.5 {
            continue;
        }
        beams.push(OfflineBeamPreview {
            start,
            end,
            shader: shader.to_owned(),
        });
    }
    beams
}

/// Extracts offline-only initial-state `misc_beam` (`ET_BEAM_2`) previews from the BSP entity
/// lump, applying resolved initial-state positions and visibility from `initial_state` when
/// available. Never spawned during live sessions or demos (the server sends `ET_BEAM_2`).
#[must_use]
pub(super) fn extract_offline_preview_beams(
    bsp: &BspMap,
    initial_state: Option<&crate::render::map_script::MapScriptInitialState>,
) -> Vec<OfflineBeamPreview> {
    extract_offline_preview_beams_from_entities(&bsp.entities, initial_state)
}
