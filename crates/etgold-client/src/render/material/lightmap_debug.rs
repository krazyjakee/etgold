//! `r_lightmap` lightmap-only debug rendering (#124).

use std::collections::HashMap;

use bevy::asset::AssetId;
use bevy::prelude::*;

use super::*;
use crate::ui::{CvarStore, DevToolsState};

/// Saved original albedo state of a [`Q3EnhancedMaterial`] while `r_lightmap 1` is active.
#[derive(Debug, Clone)]
struct SavedLightmapAlbedo {
    base_color: Color,
    base_color_texture: Option<Handle<Image>>,
    layer_modes_z: [u32; Q3_MAX_STAGE_LAYERS],
}

/// Runtime state for `r_lightmap` (lightmap-only debug rendering, Issue #124).
#[derive(Resource, Debug, Default)]
pub struct LightmapDebugState {
    /// Whether lightmap-only mode is currently applied to world materials.
    pub active: bool,
    saved: HashMap<AssetId<Q3EnhancedMaterial>, SavedLightmapAlbedo>,
}

/// Applies or restores `r_lightmap` lightmap-only rendering across all baked-lit
/// [`Q3EnhancedMaterial`] assets.
pub fn apply_lightmap_debug_mode(
    enabled: bool,
    state: &mut LightmapDebugState,
    materials: &mut Assets<Q3EnhancedMaterial>,
) {
    if enabled {
        // Prune handles that were removed on map switch.
        state.saved.retain(|id, _| materials.get(*id).is_some());

        let ids: Vec<AssetId<Q3EnhancedMaterial>> = materials
            .iter()
            .filter(|(id, mat)| {
                !state.saved.contains_key(id)
                    && (mat.extension.params.flags
                        & (Q3_FLAG_HAS_LIGHTMAP | Q3_FLAG_VERTEX_LIGHT | Q3_FLAG_BAKED_LIGHT))
                        != 0
            })
            .map(|(id, _)| id)
            .collect();

        for id in ids {
            let Some(mut mat) = materials.get_mut(id) else {
                continue;
            };
            state.saved.insert(
                id,
                SavedLightmapAlbedo {
                    base_color: mat.base.base_color,
                    base_color_texture: mat.base.base_color_texture.clone(),
                    layer_modes_z: [
                        mat.extension.params.layers[0].modes.z,
                        mat.extension.params.layers[1].modes.z,
                        mat.extension.params.layers[2].modes.z,
                    ],
                },
            );
            if mat.base.base_color_texture.is_some() {
                mat.base.base_color_texture = None;
            }
            if mat.base.base_color != Color::WHITE {
                mat.base.base_color = Color::WHITE;
            }
            for layer in &mut mat.extension.params.layers {
                layer.modes.z &= !Q3_LAYER_ACTIVE;
            }
        }
        state.active = true;
    } else if state.active || !state.saved.is_empty() {
        for (id, saved) in state.saved.drain() {
            if let Some(mut mat) = materials.get_mut(id) {
                mat.base.base_color = saved.base_color;
                mat.base.base_color_texture = saved.base_color_texture;
                for (layer, orig_z) in mat
                    .extension
                    .params
                    .layers
                    .iter_mut()
                    .zip(saved.layer_modes_z)
                {
                    layer.modes.z = orig_z;
                }
            }
        }
        state.active = false;
    }
}

/// Synchronises the `r_lightmap` debug cvar with [`Q3EnhancedMaterial`] assets so toggling
/// lightmap-only mode strips/restores diffuse albedo cleanly in real time.
///
/// While active, only newly created materials (map loads, remap targets, model cache
/// variants) need stripping: they are detected by the asset count changing or an
/// [`AssetEvent::Added`], never by `Assets` change detection, which every animated material
/// write in [`update_q3_materials_system`] trips (#218).
pub fn sync_lightmap_debug_system(
    cvars: Option<Res<CvarStore>>,
    devtools: Option<Res<DevToolsState>>,
    mut state: ResMut<LightmapDebugState>,
    mut materials: ResMut<Assets<Q3EnhancedMaterial>>,
    mut asset_events: MessageReader<AssetEvent<Q3EnhancedMaterial>>,
    mut last_len: Local<usize>,
) {
    let enabled = cvars
        .as_ref()
        .and_then(|c| c.0.get_bool("r_lightmap"))
        .or_else(|| devtools.as_ref().map(|d| d.lightmaps_only))
        .unwrap_or(false);
    let mut added = false;
    for event in asset_events.read() {
        added |= matches!(event, AssetEvent::Added { .. });
    }
    let mat_len = materials.len();
    let need_apply = enabled != state.active || (enabled && (added || mat_len != *last_len));
    *last_len = mat_len;
    if need_apply {
        apply_lightmap_debug_mode(enabled, &mut state, &mut materials);
        *last_len = materials.len();
    }
}
