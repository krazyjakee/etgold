//! Runtime shader remapping (#63): `remapShader` server commands and `CS_SHADERSTATE`
//! (`trap_R_RemapShader`) swap the material of every world / brush-model and `.md3` / `.mdc`
//! model surface drawn with the old shader to the new one; remapping a shader to itself (or to
//! an empty name) reverts it (ET `R_RemapShader`, #286).
//!
//! - `timeOffset`: the replacement's stage clock restarts when the remap is applied
//!   (`tess.shaderTime = floatTime - timeOffset`, where the server passes its time at the
//!   remap); remaps without an offset keep the global clock.
//! - Targets with `surfaceparm nodraw` hide the surfaces instead of drawing a missing texture.
//! - Sky surfaces are drawn by `render/sky.rs` (`SkyMaterial`) and are not remapped here.
//!
//! Bridge API: write [`ShaderRemapEvent`] messages (e.g. `ShaderRemapEvent::from(&remap)` for
//! each `etgold_cgame::CGameShaderRemap`). The table persists across map loads (configstrings
//! usually arrive before the BSP finishes loading); call [`ShaderRemapState::clear`] on
//! disconnect.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use bevy::asset::AssetId;
use bevy::light::NotShadowCaster;
use bevy::prelude::*;
use bevy::tasks::{AsyncComputeTaskPool, Task};
use etgold_bsp::BspMap;
use etgold_cgame::CGameShaderRemap;
use etgold_shader::{ShaderDef, ShaderLibrary, normalize_shader_name};
use etgold_vfs::Vfs;

use super::bsp_loader::{
    LoadedMapAssets, MapVfsResource, MergedSunShadowSource, StagedImages, SunShadowCasterBatch,
    SunShadowCasterMeta, TextureCache, build_model_shader_material, build_shader_material,
    load_shader_textures, should_skip_shadow_caster,
};
use super::material::{
    LightgridVariantKey, ModelMaterialCache, Q3EnhancedMaterial, Q3MaterialAnimations,
    map_alpha_mode, shader_uses_lightmap,
};
use super::presets::RenderSettings;

/// Maximum `.script` size scanned for `remapshader` commands (4 MiB, matches `map_script`).
const MAX_SCRIPT_BYTES: usize = 4 * 1024 * 1024;

/// Maximum number of concurrent background-prepared map remap lists kept before commit.
const MAX_STASHED_PREPARED_MAPS: usize = 4;

/// One parsed `remapshader <from> <to>` command from a `maps/<map>.script` file (#98).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ScriptShaderRemap {
    /// Normalized source shader name (`<from>`).
    pub from: String,
    /// Normalized target shader name (`<to>`).
    pub to: String,
}

/// Pre-staged remap target template specification discovered from `maps/<map>.script` (#98).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct PrewarmRemapTarget {
    /// Normalized target shader name (`<to>`).
    pub shader: String,
    /// Whether the target will be applied to a lightmapped BSP surface.
    pub has_lightmap: bool,
    /// Whether the target will be applied to a dynamic `.md3`/`.mdc` model surface.
    pub is_model: bool,
}

/// `.script` `remapshader` targets resolved during background `prepare_map` (#98).
#[derive(Debug, Clone, Default)]
pub(crate) struct PreparedMapRemaps {
    /// Deduplicated target templates to pre-stage textures and materials for.
    pub targets: Vec<PrewarmRemapTarget>,
    /// Deduplicated `<from> -> <to>` pairs from `maps/<map>.script`.
    pub pairs: Vec<ScriptShaderRemap>,
}

/// Pre-built remap target material metadata consumed by
/// [`super::pipeline_warmup::spawn_map_pipeline_warmup_system`] (#98).
#[derive(Debug, Clone)]
pub(crate) struct PrewarmedRemapWarmupEntry {
    /// Normalized source shader names (`<from>`) in `maps/<map>.script` that target this shader.
    pub source_shaders: Vec<String>,
    /// Pre-built template material handle.
    pub material: Handle<Q3EnhancedMaterial>,
    /// Whether this template was built for lightmapped BSP surfaces.
    pub has_lightmap: bool,
    /// Whether the target shader casts shadows (`!should_skip_shadow_caster`).
    pub casts_shadows: bool,
}

static PREPARED_MAP_REMAPS: Mutex<Vec<(usize, PreparedMapRemaps)>> = Mutex::new(Vec::new());

/// Hands off `.script` remap targets resolved during background `prepare_map` to the commit pass
/// keyed by `Arc::as_ptr(&bsp) as usize` (#98).
pub(crate) fn stash_prepared_map_remaps(bsp_ptr: usize, remaps: PreparedMapRemaps) {
    let mut guard = PREPARED_MAP_REMAPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain(|(ptr, _)| *ptr != bsp_ptr);
    if guard.len() >= MAX_STASHED_PREPARED_MAPS {
        guard.remove(0);
    }
    guard.push((bsp_ptr, remaps));
}

fn take_prepared_map_remaps(bsp_ptr: usize) -> Option<PreparedMapRemaps> {
    let mut guard = PREPARED_MAP_REMAPS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let idx = guard.iter().position(|(ptr, _)| *ptr == bsp_ptr)?;
    Some(guard.swap_remove(idx).1)
}

/// Normalized map stem (e.g. `"maps/goldrush.bsp"` -> `"goldrush"`).
fn normalize_map_stem(map_name: &str) -> &str {
    let trimmed = map_name.trim().trim_matches(['/', '\\']);
    let without_dir = trimmed.rsplit(['/', '\\']).next().unwrap_or(trimmed);
    without_dir
        .strip_suffix(".bsp")
        .or_else(|| without_dir.strip_suffix(".BSP"))
        .or_else(|| without_dir.strip_suffix(".egw"))
        .or_else(|| without_dir.strip_suffix(".EGW"))
        .unwrap_or(without_dir)
}

/// Strips `//` line comments and `/* ... */` block comments while preserving newlines and quoted
/// strings.
fn strip_script_comments(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    let mut in_quotes = false;
    while let Some(c) = chars.next() {
        if in_quotes {
            out.push(c);
            if c == '"' || c == '\n' {
                in_quotes = false;
            }
            continue;
        }
        if c == '"' {
            in_quotes = true;
            out.push(c);
        } else if c == '/' && chars.peek() == Some(&'/') {
            chars.next();
            for nc in chars.by_ref() {
                if nc == '\n' {
                    out.push('\n');
                    break;
                }
            }
        } else if c == '/' && chars.peek() == Some(&'*') {
            chars.next();
            while let Some(nc) = chars.next() {
                if nc == '\n' {
                    out.push('\n');
                } else if nc == '*' && chars.peek() == Some(&'/') {
                    chars.next();
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Splits one script statement into whitespace-separated tokens, respecting `"quoted strings"`.
fn split_script_tokens(segment: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut chars = segment.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
            continue;
        }
        if c == '"' {
            chars.next();
            let mut tok = String::new();
            for nc in chars.by_ref() {
                if nc == '"' {
                    break;
                }
                tok.push(nc);
            }
            tokens.push(tok);
        } else {
            let mut tok = String::new();
            while let Some(&nc) = chars.peek() {
                if nc.is_whitespace() || nc == '"' {
                    break;
                }
                tok.push(nc);
                chars.next();
            }
            if !tok.is_empty() {
                tokens.push(tok);
            }
        }
    }
    tokens
}

/// Parses deduplicated `remapshader <from> <to>` pairs from a W:ET `.script` file (#98).
///
/// Command matching is ASCII case-insensitive, ignores `remapshaderflush`, self-remaps, empty
/// arguments, malformed lines, `//` line comments, and `/* ... */` block comments, and respects
/// `"quoted tokens"`.
#[must_use]
pub fn parse_script_remap_pairs(script: &str) -> Vec<ScriptShaderRemap> {
    let cleaned = strip_script_comments(script);
    let mut out = Vec::new();
    let mut seen: HashSet<ScriptShaderRemap> = HashSet::new();

    for raw_line in cleaned.lines() {
        let bytes = raw_line.as_bytes();
        let mut seg_start = 0usize;
        let mut in_quotes = false;
        let mut i = 0usize;
        while i <= bytes.len() {
            let b = bytes.get(i).copied();
            if b == Some(b'"') {
                in_quotes = !in_quotes;
                i += 1;
                continue;
            }
            let is_brace = !in_quotes && matches!(b, Some(b'{') | Some(b'}'));
            if is_brace || i == bytes.len() {
                let seg = raw_line[seg_start..i].trim();
                if !seg.is_empty() {
                    let tokens = split_script_tokens(seg);
                    if tokens.len() >= 3 && tokens[0].eq_ignore_ascii_case("remapshader") {
                        let from = normalize_shader_name(&tokens[1]);
                        let to = normalize_shader_name(&tokens[2]);
                        if !from.is_empty() && !to.is_empty() && from != to {
                            let pair = ScriptShaderRemap { from, to };
                            if seen.insert(pair.clone()) {
                                out.push(pair);
                            }
                        }
                    }
                }
                seg_start = i + 1;
            }
            i += 1;
        }
    }
    out
}

/// Parses deduplicated normalized target (`<to>`) shader names from `remapshader` commands in a
/// W:ET `.script` file, preserving first-seen order (#98).
#[must_use]
pub fn parse_script_remap_targets(script: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for pair in parse_script_remap_pairs(script) {
        if seen.insert(pair.to.clone()) {
            out.push(pair.to);
        }
    }
    out
}

/// Reads `maps/<map>.script` from `vfs` (bounded by [`MAX_SCRIPT_BYTES`]) and extracts all
/// deduplicated `remapshader <from> <to>` pairs (#98).
#[must_use]
pub(crate) fn scan_map_script_remaps(vfs: &Vfs, map_name: &str) -> Vec<ScriptShaderRemap> {
    let stem = normalize_map_stem(map_name);
    if stem.is_empty() {
        return Vec::new();
    }
    let path = format!("maps/{stem}.script");
    match vfs.read_string(&path) {
        Ok(text) if text.len() <= MAX_SCRIPT_BYTES => parse_script_remap_pairs(&text),
        Ok(text) => {
            tracing::debug!(
                path,
                bytes = text.len(),
                "ignoring oversized map script while scanning remapshader targets"
            );
            Vec::new()
        }
        Err(_) => Vec::new(),
    }
}

/// Resolves `.script` `remapshader <from> <to>` commands against a map's BSP and prefetched model
/// shaders into deduplicated pre-staging targets (#98).
#[must_use]
pub(crate) fn resolve_script_remap_targets(
    pairs: &[ScriptShaderRemap],
    shaders: &ShaderLibrary,
    bsp: &BspMap,
    material_keys: &BTreeSet<(usize, bool)>,
    model_shader_names: &BTreeSet<String>,
) -> PreparedMapRemaps {
    if pairs.is_empty() {
        return PreparedMapRemaps::default();
    }
    let mut bsp_usage: HashMap<String, (bool, bool)> = HashMap::new();
    for &(shader_idx, has_lightmap) in material_keys {
        if let Some(bsp_shader) = bsp.shaders.get(shader_idx) {
            let entry = bsp_usage
                .entry(normalize_shader_name(&bsp_shader.name))
                .or_default();
            if has_lightmap {
                entry.0 = true;
            } else {
                entry.1 = true;
            }
        }
    }
    let model_shaders: HashSet<String> = model_shader_names
        .iter()
        .map(|s| normalize_shader_name(s.as_str()))
        .collect();
    resolve_script_remap_targets_from_usage(pairs, shaders, &bsp_usage, &model_shaders)
}

fn resolve_script_remap_targets_from_usage(
    pairs: &[ScriptShaderRemap],
    shaders: &ShaderLibrary,
    bsp_usage: &HashMap<String, (bool, bool)>,
    model_shaders: &HashSet<String>,
) -> PreparedMapRemaps {
    let mut targets = Vec::new();
    let mut seen: HashSet<PrewarmRemapTarget> = HashSet::new();
    let mut push_target = |shader: &str, has_lightmap: bool, is_model: bool| {
        let target = PrewarmRemapTarget {
            shader: shader.to_owned(),
            has_lightmap,
            is_model,
        };
        if seen.insert(target.clone()) {
            targets.push(target);
        }
    };

    for pair in pairs {
        let def = shaders.get_or_default_cow(&pair.to);
        if def.is_nodraw() || def.is_sky() {
            continue;
        }
        let mut matched = false;
        if let Some(&(has_lm, has_no_lm)) = bsp_usage.get(&pair.from) {
            if has_lm {
                push_target(&pair.to, true, false);
                matched = true;
            }
            if has_no_lm {
                push_target(&pair.to, false, false);
                matched = true;
            }
        }
        if model_shaders.contains(&pair.from) {
            push_target(&pair.to, false, true);
            matched = true;
        }
        if !matched {
            if pair.from.starts_with("models/") || pair.to.starts_with("models/") {
                push_target(&pair.to, false, true);
            } else {
                push_target(&pair.to, shader_uses_lightmap(&def), false);
            }
        }
    }

    PreparedMapRemaps {
        targets,
        pairs: pairs.to_vec(),
    }
}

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

/// Deduplication key for a background remap texture-decode job (#98).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RemapBaseKey {
    shader: String,
    has_lightmap: bool,
    is_model: bool,
}

/// Textures decoded off-thread on `AsyncComputeTaskPool` for an unscripted runtime remap (#98).
struct StagedRemapTextures {
    textures: TextureCache,
    images: StagedImages,
    cache_epoch: u32,
}

/// Renderer-side remap state: the [`ShaderRemapTable`] plus the shader identity of every map
/// material so surfaces can be swapped and reverted.
#[derive(Resource, Default)]
pub struct ShaderRemapState {
    /// Active remaps.
    pub table: ShaderRemapTable,
    /// `(normalized shader, has_lightmap)` of every map material built by the BSP loader.
    material_shaders: HashMap<AssetId<Q3EnhancedMaterial>, (String, bool)>,
    /// Template materials built for remap targets (one per `(target, has_lightmap, is_model,
    /// time_offset)`). Model lightgrid variants are cached solely in [`ModelMaterialCache`] so
    /// [`ModelMaterialCache::prune_unused_variants`] can evict unused buckets (#359).
    remap_materials: HashMap<RemapTargetKey, Handle<Q3EnhancedMaterial>>,
    /// Base (`time_offset = 0`) templates pre-built at map load from `maps/<map>.script`
    /// `remapshader` commands; retained across reverts for the lifetime of the current map (#98).
    prewarmed_targets: HashSet<RemapTargetKey>,
    /// Metadata for pre-built script remap targets consumed by Phase-2 pipeline warmup (#98).
    prewarmed_warmup: Vec<PrewarmedRemapWarmupEntry>,
    /// `Arc::as_ptr` of `LoadedMapAssets::bsp` for which script remap targets were pre-built (#98).
    prewarmed_bsp_ptr: Option<usize>,
    /// In-flight background texture decode jobs for unknown runtime remap targets (#98).
    pending_async: HashMap<RemapBaseKey, Task<StagedRemapTextures>>,
    /// Optional local task pool override for deterministic unit tests (avoids initializing the
    /// process-global `AsyncComputeTaskPool` `OnceLock`).
    #[cfg(test)]
    test_task_pool: Option<bevy::tasks::TaskPool>,
    /// [`SunShadowCasterBatch`] entities currently suspended because one of their baked opaque
    /// shaders is remapped to `nodraw`, translucent, alpha-masked, or a different cull mode (#359).
    suspended_casters: HashSet<Entity>,
    /// Set when the table changed and surfaces must be re-evaluated.
    dirty: bool,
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

    /// Pre-built `.script` remap target templates for Phase-2 pipeline warmup (#98).
    #[must_use]
    pub(crate) fn prewarmed_warmup_entries(&self) -> &[PrewarmedRemapWarmupEntry] {
        &self.prewarmed_warmup
    }

    /// Forgets per-map materials (map change); the remap table itself is kept.
    pub fn reset_map_materials(&mut self) {
        self.material_shaders.clear();
        self.remap_materials.clear();
        self.prewarmed_targets.clear();
        self.prewarmed_warmup.clear();
        self.prewarmed_bsp_ptr = None;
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
    /// map target, or live surface (`Arc::strong_count <= 1`, #359, #98).
    fn prune_unused_remap_materials(&mut self) {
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

fn time_offset_bits(time_offset: f32) -> u32 {
    if time_offset == 0.0 {
        0
    } else {
        time_offset.to_bits()
    }
}

/// Identity of a built remap target template material.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct RemapTargetKey {
    /// Normalized target shader.
    shader: String,
    /// Built with a BSP lightmap (always `false` for model templates).
    has_lightmap: bool,
    /// `true` for model surfaces (template built via `build_model_shader_material`).
    is_model: bool,
    /// `timeOffset` bits (`0.0` keeps the global clock).
    time_offset: u32,
}

/// Where a surface's original material came from.
struct SurfaceSource {
    /// Normalized shader name.
    shader: String,
    /// BSP lightmap (map surfaces).
    has_lightmap: bool,
    /// Model template lightgrid key (`Some(None)` = template itself), `None` for map surfaces.
    model: Option<Option<LightgridVariantKey>>,
}

/// Original (unremapped) state of a surface whose material or visibility is currently remapped.
#[derive(Component, Debug, Clone)]
pub struct RemappedSurface {
    /// Material the surface was spawned with.
    pub original: Handle<Q3EnhancedMaterial>,
    /// Mesh stashed while the surface is remapped to a `surfaceparm nodraw` target (#359).
    pub stashed_mesh: Option<Handle<Mesh>>,
    /// Whether the surface carried [`NotShadowCaster`] before it was remapped (#359).
    pub original_not_shadow_caster: bool,
}

/// Bundled asset access for building remap target materials.
#[derive(bevy::ecs::system::SystemParam)]
pub struct RemapBuildParams<'w> {
    vfs_res: Option<Res<'w, MapVfsResource>>,
    loaded_map: Option<Res<'w, LoadedMapAssets>>,
    settings: Res<'w, RenderSettings>,
    images: ResMut<'w, Assets<Image>>,
    materials: ResMut<'w, Assets<Q3EnhancedMaterial>>,
    animations: ResMut<'w, Q3MaterialAnimations>,
    texture_cache: ResMut<'w, TextureCache>,
    model_cache: Option<ResMut<'w, ModelMaterialCache>>,
    time: Option<Res<'w, Time>>,
    clock: Option<Res<'w, super::PresentationClock>>,
}

/// Map or model source of material `id`.
fn surface_source(
    state: &ShaderRemapState,
    model_cache: Option<&ModelMaterialCache>,
    id: AssetId<Q3EnhancedMaterial>,
) -> Option<SurfaceSource> {
    if let Some((shader, has_lightmap)) = state.material_shaders.get(&id) {
        return Some(SurfaceSource {
            shader: shader.clone(),
            has_lightmap: *has_lightmap,
            model: None,
        });
    }
    let (name, key) = model_cache?.q3_source(id)?;
    Some(SurfaceSource {
        shader: normalize_shader_name(name),
        has_lightmap: false,
        model: Some(key),
    })
}

/// Whether remapping a baked opaque world shader to `target` invalidates a merged
/// [`SunShadowCasterBatch`] (#359). Merged opaque casters render two-sided (`cull_mode: None`), so
/// only remaps to non-shadow-casting or non-opaque targets invalidate the cell caster.
fn remap_invalidates_merged_caster(shaders: &ShaderLibrary, target: &str) -> bool {
    let def = shaders.get_or_default_cow(target);
    should_skip_shadow_caster(&def, true) || map_alpha_mode(&def) != AlphaMode::Opaque
}

fn current_shader_clock(build: &RemapBuildParams) -> f32 {
    match (build.clock.as_deref(), build.time.as_deref()) {
        (Some(c), _) if c.is_deterministic() => c.elapsed_secs_wrapped(),
        (_, Some(t)) => t.elapsed_secs_wrapped(),
        _ => 0.0,
    }
}

/// Clones an already-built base remap template (`time_offset = 0.0`) with a restarted stage clock,
/// performing zero VFS I/O or texture decoding (#98).
fn clone_remap_template_with_clock(
    build: &mut RemapBuildParams,
    base: &Handle<Q3EnhancedMaterial>,
    time_offset: f32,
) -> Option<Handle<Q3EnhancedMaterial>> {
    let mut mat = build.materials.get(base)?.clone();
    if time_offset != 0.0 {
        mat.extension.params.light_params.w = current_shader_clock(build);
    }
    let handle = build.materials.add(mat);
    build.animations.clone_entry(base, &handle);
    Some(handle)
}

/// Synchronously builds the template material of remap target `key` (model lightgrid variants are
/// derived on demand from this cached template through [`ModelMaterialCache::q3_variant`], #359).
///
/// Called for pre-staged map targets (warm `TextureCache` hit), after an async texture-decode job
/// commits, or inline in headless worlds without an [`AsyncComputeTaskPool`].
fn build_remap_template_sync(
    build: &mut RemapBuildParams,
    shaders: &ShaderLibrary,
    key: &RemapTargetKey,
    time_offset: f32,
) -> Option<Handle<Q3EnhancedMaterial>> {
    let def = shaders.get_or_default(&key.shader);
    let settings = build.settings.clone();
    let vfs = Arc::clone(&build.vfs_res.as_ref()?.vfs);
    let handle = if key.is_model {
        build_model_shader_material(
            &def,
            &vfs,
            &settings,
            &mut build.texture_cache,
            &mut build.images,
            &mut build.materials,
            &mut build.animations,
        )
    } else {
        build_shader_material(
            &def,
            key.has_lightmap,
            &vfs,
            &settings,
            &mut build.texture_cache,
            &mut build.images,
            &mut build.materials,
            &mut build.animations,
        )
    };
    if time_offset != 0.0 {
        // The clock restarts now (`globals.time` is the wrapped elapsed time).
        let now = current_shader_clock(build);
        if let Some(mut material) = build.materials.get_mut(&handle) {
            material.extension.params.light_params.w = now;
        }
    }
    Some(handle)
}

/// Queues a background texture-decode job on [`AsyncComputeTaskPool`] for an unknown runtime
/// remap target, returning `true` when the surface should stay on its original material until
/// the job finishes (#98). Returns `false` when no task pool exists (caller builds inline).
fn try_spawn_async_remap_decode(
    state: &mut ShaderRemapState,
    build: &mut RemapBuildParams,
    shaders: &ShaderLibrary,
    base_key: RemapBaseKey,
) -> bool {
    if state.pending_async.contains_key(&base_key) {
        return true;
    }
    #[cfg(test)]
    let pool: Option<&bevy::tasks::TaskPool> = state
        .test_task_pool
        .as_ref()
        .or_else(|| AsyncComputeTaskPool::try_get().map(std::ops::Deref::deref));
    #[cfg(not(test))]
    let pool: Option<&bevy::tasks::TaskPool> =
        AsyncComputeTaskPool::try_get().map(std::ops::Deref::deref);
    let Some(pool) = pool else {
        return false;
    };
    let Some(vfs_res) = build.vfs_res.as_ref() else {
        return true;
    };
    let vfs = Arc::clone(&vfs_res.vfs);
    build.texture_cache.sync_vfs(&vfs);
    let _ = build.texture_cache.missing_fallback(&mut *build.images);
    let cache_epoch = build.texture_cache.epoch();
    let mut staged_textures = build.texture_cache.staging_copy();
    let mut staged_images = StagedImages::new(&build.images);
    let def = shaders.get_or_default(&base_key.shader);
    let settings = build.settings.clone();
    let has_lightmap = base_key.has_lightmap;
    let is_model = base_key.is_model;
    let task = pool.spawn(async move {
        load_shader_textures(
            &def,
            has_lightmap,
            is_model,
            &vfs,
            &settings,
            &mut staged_textures,
            &mut staged_images,
        );
        StagedRemapTextures {
            textures: staged_textures,
            images: staged_images,
            cache_epoch,
        }
    });
    state.pending_async.insert(base_key, task);
    true
}

/// Polls completed async remap texture-decode jobs, commits their staged images into
/// `Assets<Image>` / [`TextureCache`], builds their base templates, and marks `state.dirty` so
/// waiting surfaces swap immediately on this frame (#98).
fn poll_pending_async_remaps(state: &mut ShaderRemapState, build: &mut RemapBuildParams) {
    let mut ready: Vec<(RemapBaseKey, StagedRemapTextures)> = Vec::new();
    state.pending_async.retain(|key, task| {
        if let Some(staged) = bevy::tasks::futures::check_ready(task) {
            ready.push((key.clone(), staged));
            false
        } else {
            true
        }
    });
    if ready.is_empty() {
        return;
    }
    let shaders = build.vfs_res.as_ref().map(|r| Arc::clone(&r.shaders));
    let current_epoch = build.texture_cache.epoch();
    for (base_key, staged) in ready {
        let still_active = state
            .table
            .entries
            .values()
            .any(|e| e.new_shader == base_key.shader);
        if !still_active {
            continue;
        }
        if staged.cache_epoch != current_epoch {
            // Texture cache cleared mid-decode (e.g. `vid_restart`); re-queue cleanly.
            state.dirty = true;
            continue;
        }
        staged.images.commit(&mut build.images);
        build.texture_cache.absorb_staged(staged.textures);
        let target_key = RemapTargetKey {
            shader: base_key.shader,
            has_lightmap: base_key.has_lightmap,
            is_model: base_key.is_model,
            time_offset: 0,
        };
        if !state.remap_materials.contains_key(&target_key)
            && let Some(shaders) = shaders.as_deref()
            && let Some(handle) = build_remap_template_sync(build, shaders, &target_key, 0.0)
        {
            state.remap_materials.insert(target_key, handle);
        }
        state.dirty = true;
    }
}

/// Pre-builds template materials for every `.script` `remapshader` target of the newly committed
/// map (hitting warm `TextureCache` entries decoded off-thread in `prepare_map`) so mid-match
/// remaps perform zero VFS I/O or texture decoding and Phase-2 pipeline warmup compiles their
/// shaders upfront (#98).
fn prewarm_map_remap_targets(
    state: &mut ShaderRemapState,
    build: &mut RemapBuildParams,
    current_bsp_ptr: Option<usize>,
) {
    state.prewarmed_bsp_ptr = current_bsp_ptr;
    state.prewarmed_targets.clear();
    state.prewarmed_warmup.clear();
    let Some(bsp_ptr) = current_bsp_ptr else {
        return;
    };
    let Some(vfs_res) = build.vfs_res.as_ref() else {
        let _ = take_prepared_map_remaps(bsp_ptr);
        return;
    };
    let vfs = Arc::clone(&vfs_res.vfs);
    let shaders = Arc::clone(&vfs_res.shaders);
    let prepared = take_prepared_map_remaps(bsp_ptr).unwrap_or_else(|| {
        let Some(map_name) = build
            .loaded_map
            .as_deref()
            .and_then(|m| m.map_name.as_deref())
        else {
            return PreparedMapRemaps::default();
        };
        let pairs = scan_map_script_remaps(&vfs, map_name);
        if pairs.is_empty() {
            return PreparedMapRemaps::default();
        }
        let mut bsp_usage: HashMap<String, (bool, bool)> = HashMap::new();
        for (shader, has_lightmap) in state.material_shaders.values() {
            let entry = bsp_usage.entry(shader.clone()).or_default();
            if *has_lightmap {
                entry.0 = true;
            } else {
                entry.1 = true;
            }
        }
        resolve_script_remap_targets_from_usage(&pairs, &shaders, &bsp_usage, &HashSet::new())
    });
    if prepared.targets.is_empty() {
        return;
    }

    let mut sources_by_target: HashMap<&str, Vec<String>> = HashMap::new();
    for pair in &prepared.pairs {
        let entry = sources_by_target.entry(pair.to.as_str()).or_default();
        if !entry.iter().any(|s| s == &pair.from) {
            entry.push(pair.from.clone());
        }
    }

    for target in &prepared.targets {
        let def = shaders.get_or_default_cow(&target.shader);
        if def.is_nodraw() || def.is_sky() {
            continue;
        }
        let key = RemapTargetKey {
            shader: target.shader.clone(),
            has_lightmap: target.has_lightmap,
            is_model: target.is_model,
            time_offset: 0,
        };
        let handle = if let Some(existing) = state.remap_materials.get(&key) {
            existing.clone()
        } else if let Some(built) = build_remap_template_sync(build, &shaders, &key, 0.0) {
            state.remap_materials.insert(key.clone(), built.clone());
            built
        } else {
            continue;
        };
        state.prewarmed_targets.insert(key);
        state.prewarmed_warmup.push(PrewarmedRemapWarmupEntry {
            source_shaders: sources_by_target
                .get(target.shader.as_str())
                .cloned()
                .unwrap_or_default(),
            material: handle,
            has_lightmap: target.has_lightmap,
            casts_shadows: !should_skip_shadow_caster(&def, target.has_lightmap),
        });
    }
    tracing::debug!(
        prewarmed = state.prewarmed_warmup.len(),
        "pre-built map script remapShader target materials"
    );
}

fn sync_not_shadow_caster(
    commands: &mut Commands,
    entity: Entity,
    want_not_shadow_caster: bool,
    has_not_shadow_caster: bool,
) {
    if want_not_shadow_caster && !has_not_shadow_caster {
        commands.entity(entity).insert(NotShadowCaster);
    } else if !want_not_shadow_caster && has_not_shadow_caster {
        commands.entity(entity).remove::<NotShadowCaster>();
    }
}

/// Re-evaluates one surface. `state` and `material` stay behind their change-detecting smart
/// pointers and are only dereferenced mutably when something actually changes (#218): a full
/// pass over every world surface must not flag the untouched ones.
#[allow(clippy::too_many_arguments)]
fn apply_remap_to_surface(
    commands: &mut Commands,
    state: &mut ResMut<ShaderRemapState>,
    build: &mut RemapBuildParams,
    shaders: Option<&Arc<ShaderLibrary>>,
    entity: Entity,
    material: &mut Mut<MeshMaterial3d<Q3EnhancedMaterial>>,
    mesh3d: Option<&Mesh3d>,
    remapped: Option<&RemappedSurface>,
    merged_source: Option<&MergedSunShadowSource>,
    has_not_shadow_caster: bool,
) {
    // A surface whose material is an original (map / model) material was (re)assigned by its
    // owner (spawn, model lightgrid bucket change): that is its new original.
    let current = material.0.id();
    let (original, source) =
        if let Some(source) = surface_source(state, build.model_cache.as_deref(), current) {
            (material.0.clone(), source)
        } else if let Some(remapped) = remapped
            && let Some(source) =
                surface_source(state, build.model_cache.as_deref(), remapped.original.id())
        {
            (remapped.original.clone(), source)
        } else {
            return;
        };
    let target = state.table.resolve(&source.shader);
    if target == source.shader.as_str() {
        if let Some(remapped) = remapped {
            if material.0.id() != original.id() {
                material.0 = original;
            }
            if let Some(stashed) = &remapped.stashed_mesh
                && mesh3d.is_none()
            {
                commands.entity(entity).insert(Mesh3d(stashed.clone()));
            }
            let want_not_shadow_caster = match merged_source {
                Some(src) => !state.suspended_casters.contains(&src.caster),
                None => remapped.original_not_shadow_caster,
            };
            sync_not_shadow_caster(
                commands,
                entity,
                want_not_shadow_caster,
                has_not_shadow_caster,
            );
            commands.entity(entity).remove::<RemappedSurface>();
        } else if let Some(src) = merged_source {
            // Sibling unremapped opaque world batch in a cell whose merged sun caster was
            // suspended or restored (#359): take over or return shadow casting seamlessly.
            let want_not_shadow_caster = !state.suspended_casters.contains(&src.caster);
            sync_not_shadow_caster(
                commands,
                entity,
                want_not_shadow_caster,
                has_not_shadow_caster,
            );
        }
        return;
    }

    let target = target.to_owned();
    let time_offset = state
        .table
        .get(&source.shader)
        .map_or(0.0, |e| e.time_offset);
    let original_not_shadow_caster =
        remapped.map_or(has_not_shadow_caster, |r| r.original_not_shadow_caster);
    let existing_stashed = remapped.and_then(|r| r.stashed_mesh.clone());
    let target_def = shaders.map(|s| s.get_or_default_cow(&target));

    // `surfaceparm nodraw` targets hide the entity by stashing/removing `Mesh3d` instead of
    // allocating a `Q3_FLAG_NODRAW` material and compiling an un-warmed pipeline (#359).
    if target_def.as_deref().is_some_and(ShaderDef::is_nodraw) {
        if material.0.id() != original.id() {
            material.0 = original.clone();
        }
        let stashed = mesh3d.map(|m| m.0.clone()).or(existing_stashed);
        if mesh3d.is_some() {
            commands.entity(entity).remove::<Mesh3d>();
        }
        sync_not_shadow_caster(commands, entity, true, has_not_shadow_caster);
        let needs_update = remapped.is_none_or(|r| {
            r.original.id() != original.id()
                || r.stashed_mesh.as_ref().map(Handle::id) != stashed.as_ref().map(Handle::id)
                || r.original_not_shadow_caster != original_not_shadow_caster
        });
        if needs_update {
            commands.entity(entity).insert(RemappedSurface {
                original,
                stashed_mesh: stashed,
                original_not_shadow_caster,
            });
        }
        return;
    }

    let key = RemapTargetKey {
        shader: target,
        has_lightmap: source.has_lightmap,
        is_model: source.model.is_some(),
        time_offset: time_offset_bits(time_offset),
    };
    let template = if let Some(handle) = state.remap_materials.get(&key) {
        handle.clone()
    } else if time_offset != 0.0
        && let Some(handle) = state
            .remap_materials
            .get(&RemapTargetKey {
                time_offset: 0,
                ..key.clone()
            })
            .cloned()
            .and_then(|base| clone_remap_template_with_clock(build, &base, time_offset))
    {
        state.remap_materials.insert(key, handle.clone());
        handle
    } else {
        let Some(shaders) = shaders else {
            return;
        };
        let base_key = RemapBaseKey {
            shader: key.shader.clone(),
            has_lightmap: key.has_lightmap,
            is_model: key.is_model,
        };
        if try_spawn_async_remap_decode(state, build, shaders, base_key) {
            return;
        }
        let Some(handle) = build_remap_template_sync(build, shaders, &key, time_offset) else {
            return;
        };
        state.remap_materials.insert(key, handle.clone());
        handle
    };
    let handle = if let Some(Some(variant_key)) = source.model
        && let Some(cache) = build.model_cache.as_mut()
    {
        // Delegate lightgrid variant caching solely to `ModelMaterialCache` so
        // `prune_unused_variants` can evict unused buckets (#359).
        cache.q3_variant(
            &template,
            variant_key,
            &mut build.materials,
            &mut build.animations,
        )
    } else {
        template
    };

    if let Some(stashed) = existing_stashed
        && mesh3d.is_none()
    {
        commands.entity(entity).insert(Mesh3d(stashed));
    }

    let target_casts_shadows = if let Some(def) = target_def.as_deref() {
        !should_skip_shadow_caster(def, source.has_lightmap)
    } else if let Some(mat) = build.materials.get(&handle) {
        matches!(mat.base.alpha_mode, AlphaMode::Opaque | AlphaMode::Mask(_))
    } else {
        !original_not_shadow_caster
    };
    let orig_shader_casts_shadows = shaders
        .map(|s| {
            let orig_def = s.get_or_default_cow(&source.shader);
            !should_skip_shadow_caster(&orig_def, source.has_lightmap)
        })
        .unwrap_or(!original_not_shadow_caster);
    // Entities spawned with `NotShadowCaster` despite a shadow-casting original shader (e.g.
    // foliage-only batches, viewmodels, preview rigs) keep shadows disabled across remaps.
    let force_no_shadow = original_not_shadow_caster && orig_shader_casts_shadows;
    let want_not_shadow_caster = match merged_source {
        Some(src) => !state.suspended_casters.contains(&src.caster) || !target_casts_shadows,
        None => force_no_shadow || !target_casts_shadows,
    };
    sync_not_shadow_caster(
        commands,
        entity,
        want_not_shadow_caster,
        has_not_shadow_caster,
    );

    if remapped.is_none_or(|r| {
        r.original.id() != original.id()
            || r.stashed_mesh.is_some()
            || r.original_not_shadow_caster != original_not_shadow_caster
    }) {
        commands.entity(entity).insert(RemappedSurface {
            original,
            stashed_mesh: None,
            original_not_shadow_caster,
        });
    }
    if material.0 != handle {
        material.0 = handle;
    }
}

/// Applies queued [`ShaderRemapEvent`]s and swaps the materials of affected surfaces (also
/// handles surfaces spawned or re-assigned while remaps are active, e.g. brush models placed by
/// the bridge, new model entities and model lightgrid variant swaps).
#[allow(clippy::type_complexity)]
pub fn apply_shader_remaps_system(
    mut commands: Commands,
    mut events: MessageReader<ShaderRemapEvent>,
    mut state: ResMut<ShaderRemapState>,
    mut build: RemapBuildParams,
    sun_casters: Query<
        (Entity, &SunShadowCasterMeta, Has<Mesh3d>),
        (
            With<SunShadowCasterBatch>,
            Without<MeshMaterial3d<Q3EnhancedMaterial>>,
        ),
    >,
    mut surfaces: ParamSet<(
        Query<
            (
                Entity,
                &mut MeshMaterial3d<Q3EnhancedMaterial>,
                Option<&Mesh3d>,
                Option<&RemappedSurface>,
                Option<&MergedSunShadowSource>,
                Has<NotShadowCaster>,
            ),
            Changed<MeshMaterial3d<Q3EnhancedMaterial>>,
        >,
        Query<(
            Entity,
            &mut MeshMaterial3d<Q3EnhancedMaterial>,
            Option<&Mesh3d>,
            Option<&RemappedSurface>,
            Option<&MergedSunShadowSource>,
            Has<NotShadowCaster>,
        )>,
    )>,
) {
    for event in events.read() {
        state.apply_event(event);
    }

    // Pre-build `.script` remap targets once when a new map commits (before `PostUpdate` runs
    // `spawn_map_pipeline_warmup_system` on the same frame, #98).
    let current_bsp_ptr = build
        .loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_ref().map(|b| Arc::as_ptr(b) as usize));
    if current_bsp_ptr.is_some() && current_bsp_ptr != state.prewarmed_bsp_ptr {
        prewarm_map_remap_targets(&mut state, &mut build, current_bsp_ptr);
    }

    // Poll background texture decodes for unscripted runtime remaps without touching `state`
    // mutably on steady frames (#218, #98).
    if !state.pending_async.is_empty() {
        poll_pending_async_remaps(&mut state, &mut build);
    }

    // Nothing to do unless the table changed, or remaps are active (newly spawned surfaces
    // must pick them up).
    let full_pass = state.dirty;
    if !full_pass && state.table.is_empty() {
        return;
    }
    if full_pass {
        // Only clear the flag when it is set: an unconditional write would flag
        // `ShaderRemapState` changed on every frame a remap is active (#218).
        state.dirty = false;
    }

    if !full_pass && surfaces.p0().is_empty() {
        return;
    }

    let shaders: Option<Arc<ShaderLibrary>> =
        build.vfs_res.as_ref().map(|r| Arc::clone(&r.shaders));
    if full_pass {
        let mut next_suspended: HashSet<Entity> = HashSet::new();
        for (caster_entity, meta, has_mesh) in &sun_casters {
            let invalidated = shaders.as_deref().is_some_and(|shaders| {
                meta.shaders.iter().any(|s| {
                    let target = state.table.resolve(s);
                    target != s.as_str() && remap_invalidates_merged_caster(shaders, target)
                })
            });
            if invalidated {
                next_suspended.insert(caster_entity);
                if has_mesh {
                    commands.entity(caster_entity).remove::<Mesh3d>();
                }
            } else if !has_mesh {
                commands
                    .entity(caster_entity)
                    .insert(Mesh3d(meta.mesh.clone()));
            }
        }
        if state.suspended_casters != next_suspended {
            state.suspended_casters = next_suspended;
        }

        for (entity, mut material, mesh3d, remapped, merged_source, has_not_shadow_caster) in
            &mut surfaces.p1()
        {
            apply_remap_to_surface(
                &mut commands,
                &mut state,
                &mut build,
                shaders.as_ref(),
                entity,
                &mut material,
                mesh3d,
                remapped,
                merged_source,
                has_not_shadow_caster,
            );
        }
        state.prune_unused_remap_materials();
    } else {
        for (entity, mut material, mesh3d, remapped, merged_source, has_not_shadow_caster) in
            &mut surfaces.p0()
        {
            apply_remap_to_surface(
                &mut commands,
                &mut state,
                &mut build,
                shaders.as_ref(),
                entity,
                &mut material,
                mesh3d,
                remapped,
                merged_source,
                has_not_shadow_caster,
            );
        }
    }
}

#[cfg(test)]
mod tests;
