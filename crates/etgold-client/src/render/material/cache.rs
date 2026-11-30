//! Stage animation registries (`animMap` / `rgbGen` wave / `videoMap`), shared model
//! material template & lightgrid-variant cache, and `r_lightmap` debug overrides.

use std::collections::HashMap;
use std::sync::Arc;

use bevy::asset::AssetId;
use bevy::prelude::{Assets, Handle, Image, Res, ResMut, Resource, Vec4};
use etgold_shader::{AlphaGen, MapSource, RgbGen, ShaderStage};

use super::stages::MAX_ANIM_MAP_FREQ;
use super::*;

/// CPU-side animation state of one stage (`rgbGen`/`alphaGen` waves, `animMap` frames, and
/// `videoMap` RoQ streaming).
#[derive(Debug, Clone, Default)]
pub struct Q3StageAnimation {
    /// Stage colour generator (re-evaluated per frame when it is a wave).
    pub rgb_gen: RgbGen,
    /// Stage alpha generator (re-evaluated per frame when it is a wave).
    pub alpha_gen: AlphaGen,
    /// `animMap` frequency in frames per second.
    pub anim_frequency: f32,
    /// `animMap` frame textures (empty or a single entry for static stages).
    pub anim_frames: Vec<Handle<Image>>,
    /// Currently bound `animMap` frame.
    pub current_frame: usize,
    /// Streaming RoQ video path for `videoMap` stages, if any.
    pub video_map: Option<String>,
}

impl Q3StageAnimation {
    /// Builds the animation state of `stage` with its loaded `animMap` frame textures.
    #[must_use]
    pub fn new(stage: &ShaderStage, anim_frames: Vec<Handle<Image>>) -> Self {
        let anim_frequency = match &stage.map {
            Some(MapSource::AnimMap { frequency, .. })
                if frequency.is_finite() && *frequency > 0.0 =>
            {
                frequency.min(MAX_ANIM_MAP_FREQ)
            }
            _ => 0.0,
        };
        let video_map = match &stage.map {
            Some(MapSource::VideoMap(path)) => Some(path.clone()),
            _ => None,
        };
        Self {
            rgb_gen: stage.rgb_gen,
            alpha_gen: stage.alpha_gen,
            anim_frequency,
            anim_frames,
            current_frame: 0,
            video_map,
        }
    }

    /// Returns `true` if this stage needs CPU work over time (`animMap` frame flips, `videoMap`
    /// streaming, or `noise` waves). Other waves run on the GPU (`Q3_GPU_WAVES`) and never
    /// mutate the material asset.
    #[must_use]
    pub fn is_animated(&self) -> bool {
        self.has_cpu_wave() || self.has_anim_map() || self.video_map.is_some()
    }

    /// Returns `true` if this stage has a wave `rgbGen` or `alphaGen` (GPU- or CPU-evaluated).
    #[must_use]
    pub fn has_wave(&self) -> bool {
        matches!(self.rgb_gen, RgbGen::Wave(_)) || matches!(self.alpha_gen, AlphaGen::Wave(_))
    }

    /// Returns `true` if this stage has a wave the GPU cannot evaluate (`noise`), which
    /// [`update_q3_materials_system`] refreshes on the CPU.
    #[must_use]
    pub fn has_cpu_wave(&self) -> bool {
        matches!(self.rgb_gen, RgbGen::Wave(w) if is_cpu_wave(&w))
            || matches!(self.alpha_gen, AlphaGen::Wave(w) if is_cpu_wave(&w))
    }

    /// Returns `true` if this stage cycles multiple `animMap` frames at a positive finite rate.
    #[must_use]
    pub fn has_anim_map(&self) -> bool {
        self.anim_frames.len() > 1 && self.anim_frequency.is_finite() && self.anim_frequency > 0.0
    }

    /// Returns `true` if this stage streams from a `videoMap` RoQ asset.
    #[must_use]
    pub fn has_video_map(&self) -> bool {
        self.video_map.is_some()
    }

    /// Frame index that should be bound at `time_sec`.
    #[must_use]
    pub fn frame_at(&self, time_sec: f32) -> usize {
        self.frame_at_f64(f64::from(time_sec))
    }

    /// Full-precision `f64` frame index at `time_sec` (drift-free over multi-hour matches).
    #[must_use]
    pub fn frame_at_f64(&self, time_sec: f64) -> usize {
        anim_map_frame_f64(time_sec, self.anim_frequency, self.anim_frames.len())
    }

    pub(super) fn color_mod(&self, time_sec: f32) -> Vec4 {
        material_gen_color_mod(self.rgb_gen, self.alpha_gen, time_sec)
    }
}

/// CPU-side animation state of one [`Q3EnhancedMaterial`].
#[derive(Debug, Clone, Default)]
pub struct Q3MaterialAnimation {
    /// Base stage (bound to `StandardMaterial::base_color_texture`).
    pub base: Q3StageAnimation,
    /// Composited layers, aligned with [`Q3EnhancedUniform::layers`].
    pub layers: Vec<Q3StageAnimation>,
}

impl Q3MaterialAnimation {
    /// Returns `true` if any stage changes over time.
    #[must_use]
    pub fn is_animated(&self) -> bool {
        self.base.is_animated() || self.layers.iter().any(Q3StageAnimation::is_animated)
    }
}

/// Registry of animated materials (waves / `animMap`) updated by [`update_q3_materials_system`],
/// plus the `deformVertexes` state of shared model meshes evaluated by
/// [`crate::render::bsp_loader::update_q3_deforms_system`].
#[derive(Resource, Debug, Default)]
pub struct Q3MaterialAnimations {
    /// Animation state keyed by material asset.
    pub entries: HashMap<AssetId<Q3EnhancedMaterial>, Q3MaterialAnimation>,
    /// CPU deform state of `.md3` / `.mdc` model meshes, keyed by mesh asset (entries of
    /// dropped meshes are pruned by the deform system; kept across [`Self::clear`] because
    /// model meshes are cached across maps).
    pub model_deforms: HashMap<AssetId<Mesh>, crate::render::bsp_loader::Q3ModelDeform>,
}

impl Q3MaterialAnimations {
    /// Registers the deform state of a model surface mesh.
    pub fn register_model_deform(
        &mut self,
        mesh: &Handle<Mesh>,
        surface: crate::render::bsp_loader::Q3DeformedSurface,
    ) {
        self.model_deforms.insert(
            mesh.id(),
            crate::render::bsp_loader::Q3ModelDeform::new(surface),
        );
    }

    /// Registers `animation` for `material` if it actually animates.
    pub fn register(
        &mut self,
        material: &Handle<Q3EnhancedMaterial>,
        animation: Q3MaterialAnimation,
    ) {
        if animation.is_animated() {
            self.entries.insert(material.id(), animation);
        }
    }

    /// Clones any registered animation state from `from` to `to` (for per-instance model materials).
    pub fn clone_entry(
        &mut self,
        from: &Handle<Q3EnhancedMaterial>,
        to: &Handle<Q3EnhancedMaterial>,
    ) {
        if let Some(anim) = self.entries.get(&from.id()).cloned() {
            self.entries.insert(to.id(), anim);
        }
    }

    /// Drops all registered animations (map change).
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Returns `true` if a [`Q3EnhancedMaterial`] receives per-instance BSP lightgrid lighting (not
/// unlit, additive, fullbright or emissive). Mirrors `ModelMaterial::receives_lightgrid`.
#[must_use]
pub fn q3_receives_lightgrid(material: &Q3EnhancedMaterial) -> bool {
    !material.base.unlit
        && material.base.alpha_mode != AlphaMode::Add
        && (material.extension.params.flags & (Q3_FLAG_FULLBRIGHT | Q3_FLAG_IS_EMISSIVE)) == 0
}

/// Returns `true` if a [`StandardMaterial`] receives per-instance BSP lightgrid lighting.
#[must_use]
pub fn standard_receives_lightgrid(material: &StandardMaterial) -> bool {
    !material.unlit && material.alpha_mode != AlphaMode::Add
}

/// Quantized BSP lightgrid sample shared by every dynamic model instance standing in the same
/// lightgrid bucket, so identical models keep identical material handles and batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LightgridVariantKey {
    /// Flat lightgrid tint: 5-bit sRGB per channel (`lighting::quantize_lightgrid_color`).
    Flat([u8; 3]),
    /// Visual Lab directional lightgrid: ambient / directed linear colour in `1/64`
    /// steps and the incoming Bevy-space direction in `1/16` steps.
    Directional {
        /// Quantized linear ambient colour.
        ambient: [u16; 3],
        /// Quantized linear directed colour.
        directed: [u16; 3],
        /// Quantized normalized direction.
        dir: [i8; 3],
    },
}

impl LightgridVariantKey {
    /// Quantization steps for linear ambient/directed colours (`1/20` step: `<= 0.025` max error
    /// while letting moving characters and props reuse cached bindless material slots instead of
    /// thrashing Vulkan descriptor sets every frame).
    const LINEAR_STEPS: f32 = 20.0;
    /// Quantization steps per axis for incoming light direction (`1/8` step: `~7°` resolution).
    const DIR_STEPS: f32 = 8.0;

    /// Flat-tint key for a lightgrid `tint`.
    #[must_use]
    pub fn flat(tint: Color) -> Self {
        Self::Flat(crate::render::lighting::quantize_lightgrid_color(tint))
    }

    /// Directional key for a Visual Lab lightgrid sample `(ambient, directed, dir_bevy)`.
    #[must_use]
    pub fn directional(ambient: Vec3, directed: Vec3, dir_bevy: Vec3) -> Self {
        let lin = |v: Vec3| {
            v.to_array().map(|c| {
                let c = if c.is_finite() { c.max(0.0) } else { 0.0 };
                (c * Self::LINEAR_STEPS).round().min(f32::from(u16::MAX)) as u16
            })
        };
        let dir = dir_bevy.normalize_or(Vec3::Y);
        Self::Directional {
            ambient: lin(ambient),
            directed: lin(directed),
            dir: dir.to_array().map(|c| {
                (c * Self::DIR_STEPS)
                    .round()
                    .clamp(-Self::DIR_STEPS, Self::DIR_STEPS) as i8
            }),
        }
    }

    /// De-quantized flat tint (bucket centre), or `None` for directional keys.
    #[must_use]
    pub fn flat_tint(self) -> Option<Color> {
        match self {
            Self::Flat(q) => Some(Color::srgb(
                f32::from(q[0]) / 31.0,
                f32::from(q[1]) / 31.0,
                f32::from(q[2]) / 31.0,
            )),
            Self::Directional { .. } => None,
        }
    }

    /// De-quantized `(ambient, directed, dir_bevy)`, or `None` for flat keys.
    #[must_use]
    pub fn directional_sample(self) -> Option<(Vec3, Vec3, Vec3)> {
        match self {
            Self::Flat(_) => None,
            Self::Directional {
                ambient,
                directed,
                dir,
            } => {
                let lin =
                    |v: [u16; 3]| Vec3::from_array(v.map(|c| f32::from(c) / Self::LINEAR_STEPS));
                let d = Vec3::from_array(dir.map(|c| f32::from(c) / Self::DIR_STEPS))
                    .normalize_or(Vec3::Y);
                Some((lin(ambient), lin(directed), d))
            }
        }
    }

    /// Applies this lightgrid sample to a [`Q3EnhancedMaterial`] whose untinted albedo is
    /// `base_tint` (same uniforms as the per-entity path in `lighting.rs`).
    pub fn apply_q3(self, material: &mut Q3EnhancedMaterial, base_tint: Color) {
        let params = &mut material.extension.params;
        if let Some((amb, dir_col, dir_bevy)) = self.directional_sample() {
            material.base.base_color = base_tint;
            params.exp_info.x |= Q3_EXP_DIR_LIGHTGRID;
            params.exp_lg_ambient = Vec4::new(amb.x, amb.y, amb.z, 1.0);
            params.exp_lg_directed =
                Vec4::new(dir_col.x, dir_col.y, dir_col.z, params.exp_lg_directed.w);
            params.exp_lg_dir = Vec4::new(dir_bevy.x, dir_bevy.y, dir_bevy.z, 0.0);
        } else if let Some(tint) = self.flat_tint() {
            params.exp_info.x &= !Q3_EXP_DIR_LIGHTGRID;
            // Flat tint as the local-brightness hint of the Visual Lab IBL weight (#188, read
            // only behind `Q3_EXP_IBL`): `a = Q3_LG_FLAT_HINT` never enables directional shading.
            let lin = tint.to_linear();
            params.exp_lg_ambient = Vec4::new(lin.red, lin.green, lin.blue, Q3_LG_FLAT_HINT);
            material.base.base_color =
                crate::render::lighting::multiply_srgb_colors(base_tint, tint);
        }
    }

    /// Applies this lightgrid sample to a [`StandardMaterial`] (flat tint only; directional
    /// shading is a [`Q3EnhancedMaterial`] feature).
    pub fn apply_standard(self, material: &mut StandardMaterial, base_tint: Color) {
        let tint = self.flat_tint().unwrap_or(Color::WHITE);
        material.base_color = crate::render::lighting::multiply_srgb_colors(base_tint, tint);
    }
}

/// Shared dynamic-model material cache.
///
/// - *Templates*: one material per model surface shader, shared across every model, LOD and
///   instance (`model_material_q3`, `md3_parts_q3`, `misc_gamemodel` LODs).
/// - *Lightgrid variants*: one clone per `(template, LightgridVariantKey)`, shared by every
///   instance standing in the same lightgrid bucket, so identical models keep identical
///   material handles (GPU batching) and bucket changes swap handles instead of mutating and
///   re-uploading per-entity materials. Unlit / additive / fullbright / emissive templates are
///   returned as-is.
/// - A single missing-model placeholder `(mesh, material)`.
///
/// Call [`Self::clear`] on map change and [`Self::prune_unused_variants`] periodically.
#[derive(Resource, Debug, Default)]
pub struct ModelMaterialCache {
    q3_templates: HashMap<String, Handle<Q3EnhancedMaterial>>,
    standard_templates: HashMap<String, Handle<StandardMaterial>>,
    q3_variants:
        HashMap<(AssetId<Q3EnhancedMaterial>, LightgridVariantKey), Handle<Q3EnhancedMaterial>>,
    standard_variants:
        HashMap<(AssetId<StandardMaterial>, LightgridVariantKey), Handle<StandardMaterial>>,
    placeholder: Option<(Handle<Mesh>, Handle<StandardMaterial>)>,
    /// Reverse index of [`Self::q3_templates`] / [`Self::q3_variants`]: the template key
    /// (shader name) and, for variants, the lightgrid key of every cached material (#286
    /// `remapShader` on model surfaces).
    q3_sources: HashMap<AssetId<Q3EnhancedMaterial>, (String, Option<LightgridVariantKey>)>,
    /// Next variant-count threshold that triggers an immediate [`Self::prune_unused_variants`]
    /// pass (floored at [`Self::VARIANT_SOFT_LIMIT`]). Prevents unbounded bind-group accumulation
    /// during long matches while avoiding repeated scans when active variants genuinely exceed
    /// the soft limit.
    prune_threshold: usize,
}

impl ModelMaterialCache {
    /// Soft ceiling on cached lightgrid variants before an immediate prune is triggered.
    pub const VARIANT_SOFT_LIMIT: usize = 512;

    fn effective_prune_threshold(&self) -> usize {
        self.prune_threshold.max(Self::VARIANT_SOFT_LIMIT)
    }

    fn maybe_prune_before_insert(&mut self) {
        if self.variant_count() >= self.effective_prune_threshold() {
            self.prune_unused_variants();
        }
    }

    /// Normalized cache key of a model surface shader / texture name.
    #[must_use]
    pub fn template_key(name: &str) -> String {
        name.trim().replace('\\', "/").to_ascii_lowercase()
    }

    /// Cached [`Q3EnhancedMaterial`] template for shader `name`.
    #[must_use]
    pub fn q3_template(&self, name: &str) -> Option<Handle<Q3EnhancedMaterial>> {
        self.q3_templates.get(&Self::template_key(name)).cloned()
    }

    /// Stores the [`Q3EnhancedMaterial`] template for shader `name`.
    pub fn insert_q3_template(&mut self, name: &str, handle: Handle<Q3EnhancedMaterial>) {
        let key = Self::template_key(name);
        self.q3_sources.insert(handle.id(), (key.clone(), None));
        self.q3_templates.insert(key, handle);
    }

    /// Template key (shader name) and lightgrid variant key of a cached model material, if
    /// `id` is a [`Self::insert_q3_template`] template or one of its lightgrid variants.
    #[must_use]
    pub fn q3_source(
        &self,
        id: AssetId<Q3EnhancedMaterial>,
    ) -> Option<(&str, Option<LightgridVariantKey>)> {
        self.q3_sources
            .get(&id)
            .map(|(name, key)| (name.as_str(), *key))
    }

    /// Cached [`StandardMaterial`] template for (unscripted) texture `name`.
    #[must_use]
    pub fn standard_template(&self, name: &str) -> Option<Handle<StandardMaterial>> {
        self.standard_templates
            .get(&Self::template_key(name))
            .cloned()
    }

    /// Stores the [`StandardMaterial`] template for texture `name`.
    pub fn insert_standard_template(&mut self, name: &str, handle: Handle<StandardMaterial>) {
        self.standard_templates
            .insert(Self::template_key(name), handle);
    }

    /// Shared lightgrid variant of `template` for `key` (created on first use). Templates that
    /// do not receive lightgrid lighting (or whose asset is gone) are returned unchanged.
    pub fn q3_variant(
        &mut self,
        template: &Handle<Q3EnhancedMaterial>,
        key: LightgridVariantKey,
        materials: &mut Assets<Q3EnhancedMaterial>,
        animations: &mut Q3MaterialAnimations,
    ) -> Handle<Q3EnhancedMaterial> {
        let cache_key = (template.id(), key);
        if let Some(handle) = self.q3_variants.get(&cache_key) {
            return handle.clone();
        }
        let Some(source) = materials.get(template) else {
            return template.clone();
        };
        if !q3_receives_lightgrid(source) {
            return template.clone();
        }
        self.maybe_prune_before_insert();
        let mut variant = source.clone();
        let base_tint = source.base.base_color;
        key.apply_q3(&mut variant, base_tint);
        let handle = materials.add(variant);
        animations.clone_entry(template, &handle);
        if let Some((name, _)) = self.q3_sources.get(&template.id()) {
            let name = name.clone();
            self.q3_sources.insert(handle.id(), (name, Some(key)));
        }
        self.q3_variants.insert(cache_key, handle.clone());
        handle
    }

    /// Shared lightgrid variant of a [`StandardMaterial`] `template` for `key`.
    pub fn standard_variant(
        &mut self,
        template: &Handle<StandardMaterial>,
        key: LightgridVariantKey,
        materials: &mut Assets<StandardMaterial>,
    ) -> Handle<StandardMaterial> {
        let cache_key = (template.id(), key);
        if let Some(handle) = self.standard_variants.get(&cache_key) {
            return handle.clone();
        }
        let Some(source) = materials.get(template) else {
            return template.clone();
        };
        if !standard_receives_lightgrid(source) {
            return template.clone();
        }
        self.maybe_prune_before_insert();
        let mut variant = source.clone();
        let base_tint = source.base_color;
        key.apply_standard(&mut variant, base_tint);
        let handle = materials.add(variant);
        self.standard_variants.insert(cache_key, handle.clone());
        handle
    }

    /// Shared debug placeholder (small magenta unlit cube) for models that failed to load.
    pub fn placeholder(
        &mut self,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<StandardMaterial>,
    ) -> (Handle<Mesh>, Handle<StandardMaterial>) {
        self.placeholder
            .get_or_insert_with(|| {
                (
                    meshes.add(Cuboid::new(8.0, 8.0, 8.0)),
                    materials.add(StandardMaterial {
                        base_color: Color::srgb(1.0, 0.0, 1.0),
                        unlit: true,
                        ..default()
                    }),
                )
            })
            .clone()
    }

    /// Number of cached templates (Q3 + standard).
    #[must_use]
    pub fn template_count(&self) -> usize {
        self.q3_templates.len() + self.standard_templates.len()
    }

    /// Number of cached lightgrid variants (Q3 + standard).
    #[must_use]
    pub fn variant_count(&self) -> usize {
        self.q3_variants.len() + self.standard_variants.len()
    }

    /// Drops lightgrid variants no entity references any more (the cache holds the only
    /// strong handle), letting Bevy free the material assets.
    pub fn prune_unused_variants(&mut self) {
        fn in_use<A: Asset>(handle: &Handle<A>) -> bool {
            match handle {
                Handle::Strong(arc) => Arc::strong_count(arc) > 1,
                Handle::Uuid(..) => true,
            }
        }
        self.q3_variants.retain(|_, h| in_use(h));
        self.standard_variants.retain(|_, h| in_use(h));
        let live: std::collections::HashSet<AssetId<Q3EnhancedMaterial>> = self
            .q3_templates
            .values()
            .chain(self.q3_variants.values())
            .map(Handle::id)
            .collect();
        self.q3_sources.retain(|id, _| live.contains(id));
        self.prune_threshold =
            (self.variant_count() + Self::VARIANT_SOFT_LIMIT / 2).max(Self::VARIANT_SOFT_LIMIT);
    }

    /// Drops every cached handle (map change / disconnect).
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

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
/// write in [`update_q3_materials_system`] trips.
pub fn sync_lightmap_debug_system(
    cvars: Option<Res<crate::ui::CvarStore>>,
    devtools: Option<Res<crate::ui::DevToolsState>>,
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
