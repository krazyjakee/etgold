//! Shared dynamic-model material templates and quantized lightgrid variants (#206).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::asset::AssetId;
use bevy::prelude::*;

use super::*;
use crate::render::lighting::{multiply_srgb_colors, quantize_lightgrid_color};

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
/// lightgrid bucket (#206), so identical models keep identical material handles and batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LightgridVariantKey {
    /// Flat lightgrid tint: 5-bit sRGB per channel (`lighting::quantize_lightgrid_color`).
    Flat([u8; 3]),
    /// Directional BSP lightgrid irradiance (#189, #12): ambient / directed linear colour in
    /// `1/20` steps, incoming Bevy-space direction in `1/8` steps, and optional 3D spatial
    /// irradiance gradient for smooth lighting across large dynamic model hulls.
    Directional {
        /// Quantized linear ambient colour.
        ambient: [u16; 3],
        /// Quantized linear directed colour.
        directed: [u16; 3],
        /// Quantized normalized direction.
        dir: [i8; 3],
        /// Quantized Bevy-space 3D relative irradiance gradient (`-8..=8`, `#12`).
        grad: [i8; 3],
        /// Maximum hull offset clamp radius in 16-unit steps (`0` = disabled for viewmodels and
        /// merged static batches, `8` = 128 Quake units for dynamic models / large props).
        hull_radius_16: u8,
    },
}

impl LightgridVariantKey {
    /// Quantization steps for linear ambient/directed colours (`1/20` step: `<= 0.025` max error
    /// while letting moving characters and props reuse cached bindless material slots instead of
    /// thrashing Vulkan descriptor sets every frame).
    const LINEAR_STEPS: f32 = 20.0;
    /// Quantization steps per axis for incoming light direction (`1/8` step: `~7°` resolution).
    const DIR_STEPS: f32 = 8.0;
    /// Quantization steps per axis for 3D hull irradiance gradient (`-8..=8`).
    const GRAD_STEPS: f32 = 8.0;
    /// Maximum relative irradiance gradient magnitude per Quake unit (`#12`).
    pub const MAX_GRADIENT: f32 = 0.012;

    /// Flat-tint key for a lightgrid `tint`.
    #[must_use]
    pub fn flat(tint: Color) -> Self {
        Self::Flat(quantize_lightgrid_color(tint))
    }

    /// Directional key for a lightgrid sample `(ambient, directed, dir_bevy)` without spatial
    /// hull gradient (used for first-person viewmodels and merged multi-instance static batches).
    #[must_use]
    pub fn directional(ambient: Vec3, directed: Vec3, dir_bevy: Vec3) -> Self {
        Self::directional_with_gradient(ambient, directed, dir_bevy, Vec3::ZERO, 0.0)
    }

    /// Directional irradiance-volume key including a Bevy-space 3D relative irradiance gradient
    /// `grad_bevy` and `hull_radius` (Quake units) for smooth spatial lighting across large
    /// dynamic models (vehicles, radar dishes, cranes, constructibles, characters, `#12`).
    #[must_use]
    pub fn directional_with_gradient(
        ambient: Vec3,
        directed: Vec3,
        dir_bevy: Vec3,
        grad_bevy: Vec3,
        hull_radius: f32,
    ) -> Self {
        let lin = |v: Vec3| {
            v.to_array().map(|c| {
                let c = if c.is_finite() { c.max(0.0) } else { 0.0 };
                (c * Self::LINEAR_STEPS).round().min(f32::from(u16::MAX)) as u16
            })
        };
        let dir = dir_bevy.normalize_or(Vec3::Y);
        let hull_radius_16 = if hull_radius.is_finite() && hull_radius > 0.5 {
            (hull_radius / 16.0).round().clamp(1.0, 24.0) as u8
        } else {
            0
        };
        let grad = if hull_radius_16 > 0 {
            grad_bevy.to_array().map(|g| {
                let g = if g.is_finite() {
                    g.clamp(-Self::MAX_GRADIENT, Self::MAX_GRADIENT)
                } else {
                    0.0
                };
                ((g / Self::MAX_GRADIENT) * Self::GRAD_STEPS)
                    .round()
                    .clamp(-Self::GRAD_STEPS, Self::GRAD_STEPS) as i8
            })
        } else {
            [0; 3]
        };
        let hull_radius_16 = if grad == [0; 3] { 0 } else { hull_radius_16 };
        Self::Directional {
            ambient: lin(ambient),
            directed: lin(directed),
            dir: dir.to_array().map(|c| {
                (c * Self::DIR_STEPS)
                    .round()
                    .clamp(-Self::DIR_STEPS, Self::DIR_STEPS) as i8
            }),
            grad,
            hull_radius_16,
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
                ..
            } => {
                let lin =
                    |v: [u16; 3]| Vec3::from_array(v.map(|c| f32::from(c) / Self::LINEAR_STEPS));
                let d = Vec3::from_array(dir.map(|c| f32::from(c) / Self::DIR_STEPS))
                    .normalize_or(Vec3::Y);
                Some((lin(ambient), lin(directed), d))
            }
        }
    }

    /// De-quantized `(gradient_bevy, hull_radius)` for directional keys, or `None` for flat keys.
    #[must_use]
    pub fn directional_gradient(self) -> Option<(Vec3, f32)> {
        match self {
            Self::Flat(_) => None,
            Self::Directional {
                grad,
                hull_radius_16,
                ..
            } => {
                let g = Vec3::from_array(
                    grad.map(|c| (f32::from(c) / Self::GRAD_STEPS) * Self::MAX_GRADIENT),
                );
                Some((g, f32::from(hull_radius_16) * 16.0))
            }
        }
    }

    /// Applies this lightgrid sample to a [`Q3EnhancedMaterial`] whose untinted albedo is
    /// `base_tint` (same uniforms as the per-entity path in `lighting.rs`).
    pub fn apply_q3(self, material: &mut Q3EnhancedMaterial, base_tint: Color) {
        let params = &mut material.extension.params;
        if let Some((amb, dir_col, dir_bevy)) = self.directional_sample() {
            let (grad, hull_radius) = self.directional_gradient().unwrap_or((Vec3::ZERO, 0.0));
            material.base.base_color = base_tint;
            params.exp_info.x |= Q3_EXP_DIR_LIGHTGRID;
            params.exp_lg_ambient = Vec4::new(amb.x, amb.y, amb.z, 1.0);
            params.exp_lg_directed =
                Vec4::new(dir_col.x, dir_col.y, dir_col.z, params.exp_lg_directed.w);
            params.exp_lg_dir = Vec4::new(dir_bevy.x, dir_bevy.y, dir_bevy.z, 0.0);
            params.exp_lg_grad = Vec4::new(grad.x, grad.y, grad.z, hull_radius);
        } else if let Some(tint) = self.flat_tint() {
            params.exp_info.x &= !Q3_EXP_DIR_LIGHTGRID;
            // Flat tint as the local-brightness hint of the Visual Lab IBL weight (#188, read
            // only behind `Q3_EXP_IBL`): `a = Q3_LG_FLAT_HINT` never enables directional shading.
            let lin = tint.to_linear();
            params.exp_lg_ambient = Vec4::new(lin.red, lin.green, lin.blue, Q3_LG_FLAT_HINT);
            params.exp_lg_grad = Vec4::ZERO;
            material.base.base_color = multiply_srgb_colors(base_tint, tint);
        }
    }

    /// Applies this lightgrid sample to a [`StandardMaterial`] (flat tint only; directional
    /// shading is a [`Q3EnhancedMaterial`] feature).
    pub fn apply_standard(self, material: &mut StandardMaterial, base_tint: Color) {
        let tint = self.flat_tint().unwrap_or(Color::WHITE);
        material.base_color = multiply_srgb_colors(base_tint, tint);
    }
}

/// Shared dynamic-model material cache (#206).
///
/// - *Templates*: one material per model surface shader, shared across every model, LOD and
///   instance (`model_material_q3`, `md3_parts_q3`, `misc_gamemodel` LODs).
/// - *Lightgrid variants*: one clone per `(template, LightgridVariantKey)`, shared by every
///   instance standing in the same lightgrid bucket, so identical models keep identical
///   material handles (GPU batching) and bucket changes swap handles instead of mutating and
///   re-uploading per-entity materials. Unlit / additive / fullbright / emissive templates are
///   returned as-is.
/// - A single missing-model "ERROR" marker `(mesh, material)` (#27).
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
    /// Standalone [`Q3EnhancedMaterial`] templates (e.g. `.glb` PBR overrides, #36) registered
    /// for `remapShader` tracking without colliding with `.md3` shader names in
    /// [`Self::q3_templates`].
    remap_templates: Vec<Handle<Q3EnhancedMaterial>>,
    /// Next variant-count threshold that triggers an immediate [`Self::prune_unused_variants`]
    /// pass (floored at [`Self::VARIANT_SOFT_LIMIT`]). Prevents unbounded bind-group accumulation
    /// during long matches while avoiding repeated scans when active variants genuinely exceed
    /// the soft limit.
    prune_threshold: usize,
}

impl ModelMaterialCache {
    /// Soft ceiling on cached lightgrid variants before an immediate prune is triggered (#344).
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

    /// Registers `handle` as a template whose shader identity for `remapShader` (#63, #36) is
    /// `shader_name`, without inserting it into [`Self::q3_templates`] (used by `.glb` PBR
    /// materials so they participate in `remapShader` and lightgrid variants without colliding
    /// with `.md3` shader templates when `cl_modelOverrides` is toggled).
    pub fn register_q3_remap_source(
        &mut self,
        shader_name: &str,
        handle: Handle<Q3EnhancedMaterial>,
    ) {
        let key = Self::template_key(shader_name);
        if key.is_empty() {
            return;
        }
        self.q3_sources.insert(handle.id(), (key, None));
        self.remap_templates.push(handle);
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

    /// Shared "ERROR" billboard quad + material for models that failed to load (#27,
    /// [`crate::render::missing_model`]).
    pub fn placeholder(
        &mut self,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<StandardMaterial>,
        images: &mut Assets<Image>,
    ) -> (Handle<Mesh>, Handle<StandardMaterial>) {
        self.placeholder
            .get_or_insert_with(|| {
                crate::render::missing_model::build_marker_assets(meshes, materials, images)
            })
            .clone()
    }

    /// Number of cached templates (Q3 + standard).
    #[cfg(test)]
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
        self.remap_templates.retain(in_use);
        let live: HashSet<AssetId<Q3EnhancedMaterial>> = self
            .q3_templates
            .values()
            .chain(self.q3_variants.values())
            .chain(self.remap_templates.iter())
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
