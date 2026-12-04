//! Bevy-free synthetic scene entities, configstring synthesis, animation resolution, and
//! built-in VFX/decal event generation for offline `--scene` captures.
//!
//! All coordinates and angles remain strictly in **id Tech 3 Z-up** space (`+X` East, `+Y` North,
//! `+Z` Up). This module produces the exact `EntityState`, `InterpolatedEntity`, configstring
//! (`CS_PLAYERS`, `CS_MODELS`, `CS_SKINS`, `CS_CHARACTERS`), `CGameRenderEvent`, `CGameShotEvent`,
//! `CGameVfxEvent`, `CGameDecalEvent`, and `CGameLightEvent` records consumed by the live
//! client bridge, so offline prototypes render through the exact same pipeline as live play.

mod anim;
mod builder;
#[cfg(test)]
mod tests;
mod types;

pub use anim::{resolve_character_anim, resolve_character_anim_tables};
pub use builder::{
    SyntheticModelRecord, SyntheticPlayerRecord, SyntheticSceneBundle, SyntheticTimedEffect,
    build_continuous_effect_entity, build_synthetic_fire_shot, build_synthetic_scene,
    emit_builtin_scene_effect,
};
pub use types::{
    BuiltinSceneEffect, MAX_DLIGHT_INTENSITY, MAX_DLIGHT_RADIUS, MAX_EFFECT_RADIUS,
    MAX_EFFECT_SCALE, MAX_ENTITY_PATH_LEN, MAX_MODEL_SCALE, MAX_SCENE_DLIGHTS, MAX_SCENE_EFFECTS,
    MAX_SCENE_EFFECTS_PER_SEC, MAX_SCENE_ENTITIES, MAX_SCENE_MODELS, MAX_SCENE_PLAYERS,
    MAX_WEATHER_INTENSITY, MIN_DLIGHT_INTENSITY, MIN_DLIGHT_RADIUS, MIN_EFFECT_RADIUS,
    MIN_EFFECT_SCALE, MIN_MODEL_SCALE, SYNTHETIC_DLIGHT_BASE_ENTITY, SYNTHETIC_EFFECT_BASE_ENTITY,
    SYNTHETIC_MODEL_BASE_ENTITY, SYNTHETIC_PLAYER_BASE_ENTITY, SceneAnimRef, SceneDlightEntity,
    SceneEffectEntity, SceneEntity, SceneModelEntity, ScenePlayerEntity, SceneWeather,
    SceneWeatherKind, default_weapon_for, parse_scene_class, parse_scene_team, parse_scene_weapon,
    stock_character_path,
};
