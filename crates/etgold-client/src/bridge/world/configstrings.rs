//! `CG_ConfigString`-backed lookups: game characters, model skins, shaders and `CS_MODELS` paths.

use bevy::prelude::*;
use etgold_cgame::objectives::{CS_CHARACTERS, CS_SHADERS, CS_SKINS};

use super::assets::{is_renderable_model_path, is_tag_file_path};
use crate::bridge::ClientGameSession;

/// `MAX_CS_SHADERS` (`32`).
const MAX_CS_SHADERS: usize = etgold_cgame::objectives::MAX_CS_SHADERS as usize;
/// `MAX_CHARACTERS`.
pub(super) const MAX_CHARACTERS: i32 = 16;

/// A raw configstring of the live server (`CG_ConfigString`): `None` when unset or empty.
fn live_configstring(session: &ClientGameSession, index: u16) -> Option<&str> {
    session
        .net
        .as_ref()?
        .gamestate()?
        .configstrings
        .get(&index)
        .map(String::as_str)
        .filter(|s| !s.trim().is_empty())
}

/// `cgs.gameCharacters[index]`: the `.char` of `CS_CHARACTERS + index`.
pub(super) fn game_character(session: &ClientGameSession, index: i32) -> Option<&str> {
    let index = u16::try_from(index)
        .ok()
        .filter(|i| i32::from(*i) < MAX_CHARACTERS)?;
    // The cgame keeps `CS_CHARACTERS` (live and demo playback alike).
    session
        .cgame
        .state
        .characters
        .get(&index)
        .map(String::as_str)
        .or_else(|| live_configstring(session, CS_CHARACTERS + index).map(str::trim))
}

/// `cgs.gameModelSkins[index]`: the `.skin` of `CS_SKINS + index` (`ET_GAMEMODEL` `customSkin`).
pub(super) fn game_model_skin(session: &ClientGameSession, index: i32) -> Option<&str> {
    let index = u16::try_from(index).ok().filter(|i| *i > 0 && *i < 64)?;
    session
        .cgame
        .state
        .model_skins
        .get(&index)
        .map(String::as_str)
        .or_else(|| live_configstring(session, CS_SKINS + index).map(str::trim))
}

/// `cgs.gameShaders[index]`: shader name from `CS_SHADERS + index`, stripping a leading `*`
/// (`CG_RegisterGraphics`, `cg_main.c`).
pub(super) fn game_shader(session: &ClientGameSession, index: i32) -> Option<&str> {
    let index = usize::try_from(index)
        .ok()
        .filter(|&i| i > 0 && i < MAX_CS_SHADERS)?;
    let raw = session
        .cgame
        .state
        .shaders
        .get(&index)
        .map(String::as_str)
        .or_else(|| live_configstring(session, CS_SHADERS + index as u16))?;
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix('*').unwrap_or(trimmed).trim();
    (!stripped.is_empty()).then_some(stripped)
}

/// Renderable model path (`.md3`, `.mdc`, or `.mds`) for a `CS_MODELS` index.
pub(super) fn cs_model_ref(session: &ClientGameSession, index: i32) -> Option<&str> {
    (index > 0)
        .then(|| session.cgame.state.model_path(index as usize))
        .flatten()
        .filter(|p| is_renderable_model_path(p))
}

/// Renderable model or `.tag` path for a `CS_MODELS` index (for `CS_TAGCONNECTS` tag lookup).
pub(super) fn cs_tag_model_ref(session: &ClientGameSession, index: i32) -> Option<&str> {
    (index > 0)
        .then(|| session.cgame.state.model_path(index as usize))
        .flatten()
        .filter(|p| is_renderable_model_path(p) || is_tag_file_path(p))
}
