//! Server-driven renderer state: `CS_FOGVARS` / `CS_SKYBOXORG` / `CS_GLOBALFOGVARS` configstrings
//! cgame shader remaps (`CS_SHADERSTATE` / `remapShader`) and the snapshot area mask, cleared on
//! disconnect.

use std::collections::BTreeMap;

use bevy::prelude::*;
use etgold_cgame::CGameShaderRemap;
use etgold_cgame::objectives::{CS_FOGVARS, CS_GLOBALFOGVARS, CS_SKYBOXORG};
use etgold_net::ConnectionState;

use super::ClientGameSession;
use crate::render::{AreaMask, GlobalFogState, ShaderRemapEvent, ShaderRemapState, SkyPortalState};

/// Last applied server values, to apply only changes.
#[derive(Default)]
pub struct AppliedServerRenderState {
    connected: bool,
    fogvars: Option<String>,
    skyboxorg: Option<String>,
    globalfogvars: Option<String>,
    remaps: BTreeMap<String, CGameShaderRemap>,
}

/// Remap messages turning the `applied` table into `current` (removed entries revert to
/// themselves, which the renderer treats as "no remap").
#[must_use]
pub fn remap_diff(
    applied: &BTreeMap<String, CGameShaderRemap>,
    current: &BTreeMap<String, CGameShaderRemap>,
) -> Vec<ShaderRemapEvent> {
    let mut out: Vec<ShaderRemapEvent> = current
        .iter()
        .filter(|(key, remap)| applied.get(*key) != Some(*remap))
        .map(|(_, remap)| ShaderRemapEvent::from(remap))
        .collect();
    out.extend(
        applied
            .iter()
            .filter(|(key, _)| !current.contains_key(*key))
            .map(|(_, r)| ShaderRemapEvent::new(r.old_shader.clone(), r.old_shader.clone())),
    );
    out
}

/// `Update`: mirrors the server's fog / sky-portal configstrings and shader remaps into the
/// renderer, and resets them when the connection ends.
pub fn sync_server_render_state_system(
    session: Res<ClientGameSession>,
    mut applied: Local<AppliedServerRenderState>,
    mut sky: ResMut<SkyPortalState>,
    mut fog: ResMut<GlobalFogState>,
    mut remap_state: ResMut<ShaderRemapState>,
    mut remaps: MessageWriter<ShaderRemapEvent>,
    area_mask: Option<ResMut<AreaMask>>,
) {
    let gamestate = session
        .net
        .as_ref()
        .filter(|n| n.state() >= ConnectionState::Primed)
        .and_then(|n| n.gamestate());
    // `cg.refdef.areamask = cg.snap->areamask` (closed area-portal doors, #280).
    if let Some(mut area_mask) = area_mask {
        let mask = gamestate
            .and(session.cgame.interpolator.snap())
            .map_or(&[][..], |snap| snap.area_mask.as_slice());
        if area_mask.0 != mask {
            area_mask.0 = mask.to_vec();
        }
    }
    let Some(gs) = gamestate else {
        if applied.connected {
            sky.clear_server();
            fog.clear_server();
            remap_state.clear();
            *applied = AppliedServerRenderState::default();
        }
        return;
    };
    applied.connected = true;

    let cs = |index: u16| gs.configstrings.get(&index).map_or("", String::as_str);
    let fogvars = cs(CS_FOGVARS);
    if applied.fogvars.as_deref() != Some(fogvars) {
        fog.apply_cs_fogvars(fogvars);
        applied.fogvars = Some(fogvars.to_owned());
    }
    // Numbered per mod below `CS_MODELS` (No Quarter: 30).
    let globalfog = session
        .cgame
        .state
        .wire_configstring_index(CS_GLOBALFOGVARS)
        .map_or("", &cs);
    if applied.globalfogvars.as_deref() != Some(globalfog) {
        fog.apply_cs_globalfogvars(globalfog);
        applied.globalfogvars = Some(globalfog.to_owned());
    }
    let skybox = cs(CS_SKYBOXORG);
    if applied.skyboxorg.as_deref() != Some(skybox) {
        sky.set_from_configstring(skybox);
        applied.skyboxorg = Some(skybox.to_owned());
    }

    let current = &session.cgame.state.shader_remaps;
    if *current != applied.remaps {
        for ev in remap_diff(&applied.remaps, current) {
            remaps.write(ev);
        }
        applied.remaps.clone_from(current);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remap(old: &str, new: &str) -> (String, CGameShaderRemap) {
        (
            old.to_owned(),
            CGameShaderRemap {
                old_shader: old.to_owned(),
                new_shader: new.to_owned(),
                time_offset: 0.0,
            },
        )
    }

    #[test]
    fn remap_diff_sends_new_changed_and_reverted_entries() {
        let applied: BTreeMap<_, _> = [remap("a", "b"), remap("c", "d")].into();
        let current: BTreeMap<_, _> = [remap("a", "b"), remap("e", "f")].into();
        let diff = remap_diff(&applied, &current);
        assert_eq!(
            diff,
            vec![
                ShaderRemapEvent::new("e", "f"),
                ShaderRemapEvent::new("c", "c")
            ]
        );
    }
}
