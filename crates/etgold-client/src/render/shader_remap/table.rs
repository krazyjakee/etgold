//! Shader remap event, pure remap lookup table, and renderer-side `ShaderRemapState`.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::asset::AssetId;
use bevy::prelude::*;
use bevy::tasks::Task;
use etgold_cgame::CGameShaderRemap;
use etgold_shader::normalize_shader_name;

use super::script_scan::{PreparedMapRemaps, PrewarmedRemapWarmupEntry};
use crate::render::bsp_loader::{StagedImages, TextureCache};
use crate::render::material::Q3EnhancedMaterial;

/// Message requesting a renderer shader remap (`trap_R_RemapShader(old, new, timeOffset)`).
#[derive(Message, Debug, Clone, PartialEq)]
pub struct ShaderRemapEvent {
    /// Shader to replace on every surface that uses it.
    pub old_shader: String,
    /// Replacement shader (empty or equal to `old_shader` reverts the remap).
    pub new_shader: String,
    /// Shader time offset in seconds (server time of the remap; `0` keeps the global clock).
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
    pub(super) entries: HashMap<String, ShaderRemapEntry>,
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

/// Deduplication key for a background remap texture-decode job.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct RemapBaseKey {
    pub(super) shader: String,
    pub(super) has_lightmap: bool,
    pub(super) is_model: bool,
}

/// Textures decoded off-thread on `AsyncComputeTaskPool` for an unscripted runtime remap.
pub(super) struct StagedRemapTextures {
    pub(super) textures: TextureCache,
    pub(super) images: StagedImages,
    pub(super) cache_epoch: u32,
}

pub(super) fn time_offset_bits(time_offset: f32) -> u32 {
    if time_offset == 0.0 {
        0
    } else {
        time_offset.to_bits()
    }
}

/// Identity of a built remap target template material.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct RemapTargetKey {
    /// Normalized target shader.
    pub(super) shader: String,
    /// Built with a BSP lightmap (always `false` for model templates).
    pub(super) has_lightmap: bool,
    /// `true` for model surfaces (template built via `build_model_shader_material`).
    pub(super) is_model: bool,
    /// `timeOffset` bits (`0.0` keeps the global clock).
    pub(super) time_offset: u32,
}

/// Renderer-side remap state: the [`ShaderRemapTable`] plus the shader identity of every map
/// material so surfaces can be swapped and reverted.
#[derive(Resource, Default)]
pub struct ShaderRemapState {
    /// Active remaps.
    pub table: ShaderRemapTable,
    /// `(normalized shader, has_lightmap)` of every map material built by the BSP loader.
    pub(super) material_shaders: HashMap<AssetId<Q3EnhancedMaterial>, (String, bool)>,
    /// Template materials built for remap targets (one per `(target, has_lightmap, is_model,
    /// time_offset)`). Model lightgrid variants are cached solely in [`ModelMaterialCache`] so
    /// `prune_unused_variants` can evict unused buckets.
    pub(super) remap_materials: HashMap<RemapTargetKey, Handle<Q3EnhancedMaterial>>,
    /// Base (`time_offset = 0`) templates pre-built at map load from `maps/<map>.script`
    /// `remapshader` commands; retained across reverts for the lifetime of the current map.
    pub(super) prewarmed_targets: HashSet<RemapTargetKey>,
    /// Metadata for pre-built script remap targets consumed by Phase-2 pipeline warmup.
    pub(super) prewarmed_warmup: Vec<PrewarmedRemapWarmupEntry>,
    /// `Arc::as_ptr` of `LoadedMapAssets::bsp` for which script remap targets were pre-built.
    pub(super) prewarmed_bsp_ptr: Option<usize>,
    /// Script remap targets resolved during background `prepare_map`, handed off on map commit.
    pub(super) pending_prepared_remaps: Option<PreparedMapRemaps>,
    /// In-flight background texture decode jobs for unknown runtime remap targets.
    pub(super) pending_async: HashMap<RemapBaseKey, Task<StagedRemapTextures>>,
    /// Optional local task pool override for deterministic unit tests (avoids initializing the
    /// process-global `AsyncComputeTaskPool` `OnceLock`).
    #[cfg(test)]
    pub(super) test_task_pool: Option<bevy::tasks::TaskPool>,
    /// `SunShadowCasterBatch` entities currently suspended because one of their baked opaque
    /// shaders is remapped to `nodraw`, translucent, alpha-masked, or a different cull mode.
    pub(super) suspended_casters: HashSet<Entity>,
    /// Set when the table changed and surfaces must be re-evaluated.
    pub(super) dirty: bool,
}

impl std::fmt::Debug for ShaderRemapState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShaderRemapState")
            .field("table", &self.table)
            .field("material_shaders", &self.material_shaders.len())
            .field("remap_materials", &self.remap_materials.len())
            .field("prewarmed_targets", &self.prewarmed_targets.len())
            .field("pending_async", &self.pending_async.len())
            .field("suspended_casters", &self.suspended_casters.len())
            .field("dirty", &self.dirty)
            .finish()
    }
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

    /// Returns `(normalized shader, has_lightmap)` of a map material registered by the BSP loader.
    #[must_use]
    pub(crate) fn material_shader(&self, id: AssetId<Q3EnhancedMaterial>) -> Option<(&str, bool)> {
        self.material_shaders
            .get(&id)
            .map(|(shader, has_lm)| (shader.as_str(), *has_lm))
    }

    /// Pre-built `.script` remap target templates for Phase-2 pipeline warmup.
    #[must_use]
    pub(crate) fn prewarmed_warmup_entries(&self) -> &[PrewarmedRemapWarmupEntry] {
        &self.prewarmed_warmup
    }

    /// Stores `.script` remap targets resolved off-thread in `prepare_map` for the newly committed
    /// map so `apply_shader_remaps_system` can pre-build their template materials on the next run.
    pub(crate) fn set_prepared_remaps(&mut self, remaps: Option<PreparedMapRemaps>) {
        self.pending_prepared_remaps = remaps;
    }

    /// Forgets per-map materials (map change); the remap table itself is kept.
    pub fn reset_map_materials(&mut self) {
        self.material_shaders.clear();
        self.remap_materials.clear();
        self.prewarmed_targets.clear();
        self.prewarmed_warmup.clear();
        self.prewarmed_bsp_ptr = None;
        self.pending_prepared_remaps = None;
        self.pending_async.clear();
        self.suspended_casters.clear();
        self.dirty = true;
    }

    /// Clears all remaps (disconnect), reverting surfaces on the next update.
    pub fn clear(&mut self) {
        if self.table.clear() {
            self.dirty = true;
        }
        self.remap_materials.clear();
        self.prewarmed_targets.clear();
        self.prewarmed_warmup.clear();
        self.prewarmed_bsp_ptr = None;
        self.pending_prepared_remaps = None;
        self.pending_async.clear();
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

    /// Drops remap template handles no longer referenced by any active remap target, pre-staged
    /// map target, or live surface (`Arc::strong_count <= 1`).
    pub(super) fn prune_unused_remap_materials(&mut self) {
        let active_targets: HashSet<(&str, u32)> = self
            .table
            .entries
            .values()
            .map(|e| (e.new_shader.as_str(), time_offset_bits(e.time_offset)))
            .collect();
        let prewarmed = &self.prewarmed_targets;
        self.remap_materials.retain(|key, handle| {
            if prewarmed.contains(key)
                || active_targets.contains(&(key.shader.as_str(), key.time_offset))
            {
                return true;
            }
            match handle {
                Handle::Strong(arc) => Arc::strong_count(arc) > 1,
                Handle::Uuid(..) => false,
            }
        });
    }
}
