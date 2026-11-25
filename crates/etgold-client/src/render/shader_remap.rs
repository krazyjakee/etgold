//! Runtime shader remapping (#63): `remapShader` server commands and `CS_SHADERSTATE`
//! (`trap_R_RemapShader`) swap the material of every world / brush-model surface drawn with
//! the old shader to the new one; remapping a shader to itself (or to an empty name) reverts it.
//!
//! Bridge API: write [`ShaderRemapEvent`] messages (e.g. `ShaderRemapEvent::from(&remap)` for
//! each `etgold_cgame::CGameShaderRemap`). The table persists across map loads (configstrings
//! usually arrive before the BSP finishes loading); call [`ShaderRemapState::clear`] on
//! disconnect.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::asset::AssetId;
use bevy::prelude::*;
use etgold_cgame::CGameShaderRemap;
use etgold_shader::{ShaderLibrary, normalize_shader_name};

use super::bsp_loader::{MapVfsResource, TextureCache, build_shader_material};
use super::material::{Q3EnhancedMaterial, Q3MaterialAnimations};
use super::presets::RenderSettings;

/// Message requesting a renderer shader remap (`trap_R_RemapShader(old, new, timeOffset)`).
#[derive(Message, Debug, Clone, PartialEq)]
pub struct ShaderRemapEvent {
    /// Shader to replace on every surface that uses it.
    pub old_shader: String,
    /// Replacement shader (empty or equal to `old_shader` reverts the remap).
    pub new_shader: String,
    /// Shader time offset in seconds (recorded; stage clocks are global in ETGold).
    pub time_offset: f32,
}

impl ShaderRemapEvent {
    /// Creates a remap of `old_shader` to `new_shader`.
    #[must_use]
    pub fn new(old_shader: impl Into<String>, new_shader: impl Into<String>) -> Self {
        Self {
            old_shader: old_shader.into(),
            new_shader: new_shader.into(),
            time_offset: 0.0,
        }
    }
}

impl From<&CGameShaderRemap> for ShaderRemapEvent {
    fn from(remap: &CGameShaderRemap) -> Self {
        Self {
            old_shader: remap.old_shader.clone(),
            new_shader: remap.new_shader.clone(),
            time_offset: remap.time_offset,
        }
    }
}

/// One active remap entry.
#[derive(Debug, Clone, PartialEq)]
pub struct ShaderRemapEntry {
    /// Normalized replacement shader name.
    pub new_shader: String,
    /// Time offset in seconds.
    pub time_offset: f32,
}

/// Pure remap table keyed by normalized shader name (ET `shader_t::remappedShader`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ShaderRemapTable {
    entries: HashMap<String, ShaderRemapEntry>,
}

impl ShaderRemapTable {
    /// Applies a remap; returns `true` if the table changed. Remapping to itself or to an
    /// empty name removes the entry (revert).
    pub fn apply(&mut self, old_shader: &str, new_shader: &str, time_offset: f32) -> bool {
        let old = normalize_shader_name(old_shader);
        if old.is_empty() {
            return false;
        }
        let new = normalize_shader_name(new_shader);
        if new.is_empty() || new == old {
            return self.entries.remove(&old).is_some();
        }
        let entry = ShaderRemapEntry {
            new_shader: new,
            time_offset,
        };
        if self.entries.get(&old) == Some(&entry) {
            return false;
        }
        self.entries.insert(old, entry);
        true
    }

    /// Shader actually drawn for `shader` (single hop, like ET which follows one
    /// `remappedShader` pointer).
    #[must_use]
    pub fn resolve<'a>(&'a self, shader: &'a str) -> &'a str {
        let key = normalize_shader_name(shader);
        self.entries
            .get(&key)
            .map_or(shader, |e| e.new_shader.as_str())
    }

    /// Active entry for `shader`, if remapped.
    #[must_use]
    pub fn get(&self, shader: &str) -> Option<&ShaderRemapEntry> {
        self.entries.get(&normalize_shader_name(shader))
    }

    /// Number of active remaps.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no remap is active.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Removes every remap; returns `true` if anything was removed.
    pub fn clear(&mut self) -> bool {
        let had = !self.entries.is_empty();
        self.entries.clear();
        had
    }
}

/// Renderer-side remap state: the [`ShaderRemapTable`] plus the shader identity of every map
/// material so surfaces can be swapped and reverted.
#[derive(Resource, Debug, Default)]
pub struct ShaderRemapState {
    /// Active remaps.
    pub table: ShaderRemapTable,
    /// `(normalized shader, has_lightmap)` of every map material built by the BSP loader.
    material_shaders: HashMap<AssetId<Q3EnhancedMaterial>, (String, bool)>,
    /// Materials built for remap targets, keyed by `(normalized shader, has_lightmap)`.
    remap_materials: HashMap<(String, bool), Handle<Q3EnhancedMaterial>>,
    /// Set when the table changed and surfaces must be re-evaluated.
    dirty: bool,
}

impl ShaderRemapState {
    /// Records the shader a map material was built from (called by the BSP loader).
    pub fn register_material(
        &mut self,
        material: &Handle<Q3EnhancedMaterial>,
        shader: &str,
        has_lightmap: bool,
    ) {
        self.material_shaders
            .insert(material.id(), (normalize_shader_name(shader), has_lightmap));
    }

    /// Forgets per-map materials (map change); the remap table itself is kept.
    pub fn reset_map_materials(&mut self) {
        self.material_shaders.clear();
        self.remap_materials.clear();
        self.dirty = true;
    }

    /// Clears all remaps (disconnect), reverting surfaces on the next update.
    pub fn clear(&mut self) {
        if self.table.clear() {
            self.dirty = true;
        }
    }

    /// Applies a [`ShaderRemapEvent`].
    pub fn apply_event(&mut self, event: &ShaderRemapEvent) {
        if self
            .table
            .apply(&event.old_shader, &event.new_shader, event.time_offset)
        {
            self.dirty = true;
        }
    }
}

/// Original (unremapped) material of a surface whose material is currently remapped.
#[derive(Component, Debug, Clone)]
pub struct RemappedSurface {
    /// Material the surface was spawned with.
    pub original: Handle<Q3EnhancedMaterial>,
}

/// Bundled asset access for building remap target materials.
#[derive(bevy::ecs::system::SystemParam)]
pub struct RemapBuildParams<'w> {
    vfs_res: Option<Res<'w, MapVfsResource>>,
    settings: Res<'w, RenderSettings>,
    images: ResMut<'w, Assets<Image>>,
    materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    animations: ResMut<'w, Q3MaterialAnimations>,
    texture_cache: ResMut<'w, TextureCache>,
}

fn apply_remap_to_surface(
    commands: &mut Commands,
    state: &mut ShaderRemapState,
    build: &mut RemapBuildParams,
    shaders: Option<&Arc<ShaderLibrary>>,
    entity: Entity,
    material: &mut MeshMaterial3d<Q3EnhancedMaterial>,
    remapped: Option<&RemappedSurface>,
) {
    let original = remapped.map_or_else(|| material.0.clone(), |r| r.original.clone());
    let Some((shader, has_lightmap)) = state.material_shaders.get(&original.id()).cloned() else {
        return;
    };
    let target = state.table.resolve(&shader).to_owned();
    if target == shader {
        if remapped.is_some() {
            material.0 = original;
            commands.entity(entity).remove::<RemappedSurface>();
        }
        return;
    }

    let key = (target.clone(), has_lightmap);
    let handle = if let Some(handle) = state.remap_materials.get(&key) {
        handle.clone()
    } else {
        let (Some(vfs_res), Some(shaders)) = (build.vfs_res.as_ref(), shaders) else {
            return;
        };
        let vfs = Arc::clone(&vfs_res.vfs);
        let def = shaders.get_or_default(&target);
        let settings = build.settings.clone();
        let handle = build_shader_material(
            &def,
            has_lightmap,
            &vfs,
            &settings,
            &mut build.texture_cache,
            &mut build.images,
            &mut build.materials,
            &mut build.animations,
        );
        state.remap_materials.insert(key, handle.clone());
        handle
    };
    if material.0 != handle {
        material.0 = handle;
    }
    if remapped.is_none() {
        commands.entity(entity).insert(RemappedSurface { original });
    }
}

/// Applies queued [`ShaderRemapEvent`]s and swaps the materials of affected surfaces (also
/// handles surfaces spawned while remaps are active, e.g. brush models placed by the bridge).
#[allow(clippy::type_complexity)]
pub fn apply_shader_remaps_system(
    mut commands: Commands,
    mut events: MessageReader<ShaderRemapEvent>,
    mut state: ResMut<ShaderRemapState>,
    mut build: RemapBuildParams,
    mut surfaces: ParamSet<(
        Query<
            (
                Entity,
                &mut MeshMaterial3d<Q3EnhancedMaterial>,
                Option<&RemappedSurface>,
            ),
            Added<MeshMaterial3d<Q3EnhancedMaterial>>,
        >,
        Query<(
            Entity,
            &mut MeshMaterial3d<Q3EnhancedMaterial>,
            Option<&RemappedSurface>,
        )>,
    )>,
) {
    for event in events.read() {
        state.apply_event(event);
    }
    // Nothing to do unless the table changed, or remaps are active (newly spawned surfaces
    // must pick them up).
    let full_pass = state.dirty;
    if !full_pass && state.table.is_empty() {
        return;
    }
    state.dirty = false;

    if !full_pass && surfaces.p0().is_empty() {
        return;
    }

    let shaders: Option<Arc<ShaderLibrary>> =
        build.vfs_res.as_ref().map(|r| Arc::clone(&r.shaders));
    if full_pass {
        for (entity, mut material, remapped) in &mut surfaces.p1() {
            apply_remap_to_surface(
                &mut commands,
                &mut state,
                &mut build,
                shaders.as_ref(),
                entity,
                &mut material,
                remapped,
            );
        }
    } else {
        for (entity, mut material, remapped) in &mut surfaces.p0() {
            apply_remap_to_surface(
                &mut commands,
                &mut state,
                &mut build,
                shaders.as_ref(),
                entity,
                &mut material,
                remapped,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remap_table_applies_resolves_and_reverts() {
        let mut table = ShaderRemapTable::default();
        assert!(table.apply("textures/radar/door_off.tga", "textures/radar/door_on", 1.5));
        assert_eq!(table.len(), 1);
        assert_eq!(
            table.resolve("Textures/Radar/Door_Off"),
            "textures/radar/door_on"
        );
        assert_eq!(
            table.get("textures/radar/door_off").map(|e| e.time_offset),
            Some(1.5)
        );
        // Unrelated shaders resolve to themselves.
        assert_eq!(table.resolve("textures/x/y"), "textures/x/y");
        // Re-applying the same remap is not a change.
        assert!(!table.apply("textures/radar/door_off", "textures/radar/door_on", 1.5));
        // Retargeting is a change; single hop only.
        assert!(table.apply("textures/radar/door_on", "textures/radar/door_broken", 0.0));
        assert_eq!(
            table.resolve("textures/radar/door_off"),
            "textures/radar/door_on"
        );
        // Remapping to itself or to an empty name reverts.
        assert!(table.apply("textures/radar/door_off", "textures/radar/door_off", 0.0));
        assert!(table.apply("textures/radar/door_on", "", 0.0));
        assert!(table.is_empty());
        assert!(!table.apply("textures/radar/door_on", "", 0.0));
        assert!(!table.apply("", "textures/a", 0.0));
    }

    #[test]
    fn remap_state_tracks_dirty_and_converts_cgame_remaps() {
        let mut state = ShaderRemapState::default();
        let remap = CGameShaderRemap {
            old_shader: "textures/a".into(),
            new_shader: "textures/b".into(),
            time_offset: 2.0,
        };
        state.apply_event(&ShaderRemapEvent::from(&remap));
        assert!(state.dirty);
        assert_eq!(state.table.resolve("textures/a"), "textures/b");
        state.dirty = false;
        state.clear();
        assert!(state.dirty && state.table.is_empty());
    }
}
