//! Shared dynamic-model material templates and quantized lightgrid variants.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use bevy::asset::{AssetId, RenderAssetUsages, uuid_handle};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat, TextureUsages};

use super::*;
use crate::render::lighting::{f32_to_f16_bits, multiply_srgb_colors, quantize_lightgrid_color};

/// Returns `true` if a [`Q3EnhancedMaterial`] receives per-instance BSP lightgrid lighting (not
/// unlit, additive, fullbright or emissive). Mirrors `ModelMaterial::receives_lightgrid`.
#[must_use]
pub fn q3_receives_lightgrid(material: &Q3EnhancedMaterial) -> bool {
    !material.base.unlit
        && material.base.alpha_mode != AlphaMode::Add
        && (material.extension.params.flags & (Q3_FLAG_FULLBRIGHT | Q3_FLAG_IS_EMISSIVE)) == 0
}

/// Returns `true` if a [`Q3EnhancedMaterial`] can receive per-instance directional lightgrid data
/// via `MeshTag` -> [`ModelMaterialCache::LIGHTGRID_TABLE_TEXTURE_HANDLE`] (bound at
/// `deluxemap_texture`, `@binding(108)`). Excludes unlit/fullbright/emissive materials,
/// lightmapped/deluxemapped world surfaces, and shaders that use `MeshTag` for `rgbGen`/`alphaGen
/// entity`.
#[must_use]
pub fn q3_supports_instanced_lightgrid(material: &Q3EnhancedMaterial) -> bool {
    let params = &material.extension.params;
    let entity_mask = Q3_EXT_RGB_ENTITY
        | Q3_EXT_RGB_ONE_MINUS_ENTITY
        | Q3_EXT_ALPHA_ENTITY
        | Q3_EXT_ALPHA_ONE_MINUS_ENTITY;
    let uses_entity_tag = (params.stage_ext[0].modes.x
        | params.stage_ext[1].modes.x
        | params.stage_ext[2].modes.x
        | params.stage_ext[3].modes.x)
        & entity_mask
        != 0;
    q3_receives_lightgrid(material)
        && !uses_entity_tag
        && (params.flags & Q3_FLAG_HAS_LIGHTMAP) == 0
        && (params.exp_info.w & Q3_DELUXE_ACTIVE) == 0
        && material.extension.deluxemap_texture.is_none()
}

#[inline]
fn sanitize_lg_f16(v: f32) -> u16 {
    if v.is_finite() {
        f32_to_f16_bits(v.clamp(-65_504.0, 65_504.0))
    } else {
        0
    }
}

#[inline]
fn write_lg_texel(bytes: &mut [u8], texel_idx: usize, rgba: [f32; 4]) {
    let off = texel_idx * 8;
    for (i, v) in rgba.into_iter().enumerate() {
        let le = sanitize_lg_f16(v).to_le_bytes();
        bytes[off + i * 2] = le[0];
        bytes[off + i * 2 + 1] = le[1];
    }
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
    /// Directional BSP lightgrid irradiance: ambient / directed linear colour in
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
            // Flat tint as the local-brightness hint of the Visual Lab IBL weight (read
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

/// Shared dynamic-model material cache.
///
/// - *Templates*: one material per model surface shader, shared across every model, LOD and
///   instance (`model_material_q3`, `md3_parts_q3`, `misc_gamemodel` LODs).
/// - *Lightgrid variants*: one clone per `(template, LightgridVariantKey)`, shared by every
///   instance standing in the same lightgrid bucket, so identical models keep identical
///   material handles (GPU batching) and bucket changes swap handles instead of mutating and
///   re-uploading per-entity materials. Unlit / additive / fullbright / emissive templates are
///   returned as-is.
/// - A single missing-model "ERROR" marker `(mesh, material)`.
///
/// Call [`Self::clear`] on map change and [`Self::prune_unused_variants`] periodically.
#[derive(Resource, Debug, Default)]
pub struct ModelMaterialCache {
    q3_templates: HashMap<String, Handle<Q3EnhancedMaterial>>,
    standard_templates: HashMap<String, Handle<StandardMaterial>>,
    q3_variants:
        HashMap<(AssetId<Q3EnhancedMaterial>, LightgridVariantKey), Handle<Q3EnhancedMaterial>>,
    /// Single shared per-instance directional lightgrid variant per template: cloned at
    /// most once per shader template so moving `LightgridLit` entities share one immutable
    /// material handle and fetch per-instance irradiance via `MeshTag`.
    q3_instanced_variants: HashMap<AssetId<Q3EnhancedMaterial>, Handle<Q3EnhancedMaterial>>,
    standard_variants:
        HashMap<(AssetId<StandardMaterial>, LightgridVariantKey), Handle<StandardMaterial>>,
    placeholder: Option<(Handle<Mesh>, Handle<StandardMaterial>)>,
    /// Reverse index of [`Self::q3_templates`] / [`Self::q3_variants`] /
    /// [`Self::q3_instanced_variants`]: the template key (shader name) and, for keyed variants,
    /// the lightgrid key of every cached material (`remapShader` on model surfaces).
    q3_sources: HashMap<AssetId<Q3EnhancedMaterial>, (String, Option<LightgridVariantKey>)>,
    /// Standalone [`Q3EnhancedMaterial`] templates (e.g. `.glb` PBR overrides) registered
    /// for `remapShader` tracking without colliding with `.md3` shader names in
    /// [`Self::q3_templates`].
    remap_templates: Vec<Handle<Q3EnhancedMaterial>>,
    /// Next variant-count threshold that triggers an immediate [`Self::prune_unused_variants`]
    /// pass (floored at [`Self::VARIANT_SOFT_LIMIT`]). Prevents unbounded bind-group accumulation
    /// during long matches while avoiding repeated scans when active variants genuinely exceed
    /// the soft limit.
    prune_threshold: usize,
    /// Root entity -> 1-based slot index (`1..1024`) in [`Self::LIGHTGRID_TABLE_TEXTURE_HANDLE`].
    lightgrid_entity_slots: HashMap<Entity, u16>,
    /// Reverse slot ownership table (`slot -> owning root entity`).
    lightgrid_slot_owners: Vec<Option<Entity>>,
    /// Reclaimed free 1-based slot indices ready for immediate reuse.
    lightgrid_free_slots: Vec<u16>,
    /// Next never-used 1-based slot index (`0` = uninitialized; first allocated slot is `1`).
    lightgrid_next_slot: u16,
    /// CPU shadow bytes (`64 × 64 × 8` bytes) backing [`Self::LIGHTGRID_TABLE_TEXTURE_HANDLE`].
    lightgrid_table_bytes: Vec<u8>,
    /// Set when [`Self::lightgrid_table_bytes`] has unuploaded edits.
    lightgrid_table_dirty: bool,
    /// Per-row dirty bitmask (`64` rows, 16 slots/row) for partial `render_queue.write_texture`.
    lightgrid_dirty_rows: u64,
    /// When `RenderApp` is active, upload dirty rows via `render_queue.write_texture` instead of
    /// mutating `Assets<Image>`.
    lightgrid_use_gpu_queue: bool,
    lightgrid_staged_generation: u64,
    lightgrid_staged_runs: Vec<(u32, u32, usize)>,
    lightgrid_staged_bytes: Vec<u8>,
}

impl ModelMaterialCache {
    /// Soft ceiling on cached lightgrid variants before an immediate prune is triggered.
    pub const VARIANT_SOFT_LIMIT: usize = 512;
    /// Stable UUID handle of the shared `64×64` `Rgba16Float` per-instance lightgrid table
    /// texture. Bound at `Q3EnhancedExtension::deluxemap_texture` (`@binding(108)`) on
    /// [`Self::q3_instanced_variant`] materials and indexed by each mesh's `MeshTag` slot.
    pub const LIGHTGRID_TABLE_TEXTURE_HANDLE: Handle<Image> =
        uuid_handle!("e7601d00-93a1-4b22-8f64-000000001109");
    /// Width (in `Rgba16Float` texels) of [`Self::LIGHTGRID_TABLE_TEXTURE_HANDLE`] (`16` slots/row).
    pub const LIGHTGRID_TABLE_WIDTH: u32 = 64;
    /// Height (in rows) of [`Self::LIGHTGRID_TABLE_TEXTURE_HANDLE`].
    pub const LIGHTGRID_TABLE_HEIGHT: u32 = 64;
    /// Byte stride of one row in [`Self::LIGHTGRID_TABLE_TEXTURE_HANDLE`] (`64 × 8 = 512` B).
    pub(crate) const LIGHTGRID_TABLE_ROW_BYTES: usize = (Self::LIGHTGRID_TABLE_WIDTH as usize) * 8;
    /// Total slots in [`Self::LIGHTGRID_TABLE_TEXTURE_HANDLE`] (slot `0` = untagged fallback;
    /// slots `1..1024` = active dynamic `LightgridLit` roots).
    pub const LIGHTGRID_TABLE_MAX_SLOTS: usize = 1024;
    /// Total byte length of [`Self::LIGHTGRID_TABLE_TEXTURE_HANDLE`] (`64 × 64 × 8`).
    pub(crate) const LIGHTGRID_TABLE_BYTES_LEN: usize =
        Self::LIGHTGRID_TABLE_ROW_BYTES * (Self::LIGHTGRID_TABLE_HEIGHT as usize);

    /// Builds the `64×64` `Rgba16Float` GPU [`Image`] backing [`Self::LIGHTGRID_TABLE_TEXTURE_HANDLE`].
    #[must_use]
    pub fn build_lightgrid_table_image(bytes: Vec<u8>) -> Image {
        let mut image = Image::new(
            Extent3d {
                width: Self::LIGHTGRID_TABLE_WIDTH,
                height: Self::LIGHTGRID_TABLE_HEIGHT,
                depth_or_array_layers: 1,
            },
            TextureDimension::D2,
            bytes,
            TextureFormat::Rgba16Float,
            RenderAssetUsages::all(),
        );
        image.texture_descriptor.usage = TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST;
        image
    }

    /// Enables or disables the `RenderApp` `render_queue.write_texture` upload path.
    pub(crate) fn set_lightgrid_use_gpu_queue(&mut self, enabled: bool) {
        self.lightgrid_use_gpu_queue = enabled;
    }

    /// Snapshot of staged dirty row uploads for `ExtractSchedule`.
    #[must_use]
    pub(crate) fn lightgrid_staged_upload(&self) -> (u64, &[(u32, u32, usize)], &[u8], &[u8]) {
        (
            self.lightgrid_staged_generation,
            &self.lightgrid_staged_runs,
            &self.lightgrid_staged_bytes,
            &self.lightgrid_table_bytes,
        )
    }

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

    /// Registers `handle` as a template whose shader identity for `remapShader` is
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

    /// Single shared per-instance directional lightgrid material for `template`.
    ///
    /// Clones `template` at most once per shader template (never per entity or per lightgrid
    /// bucket): enables `Q3_EXP_DIR_LIGHTGRID`, binds [`Self::LIGHTGRID_TABLE_TEXTURE_HANDLE`]
    /// at `deluxemap_texture` (`@binding(108)`), and sets `exp_lg_dir.w = 1.0` so
    /// `q3_enhanced.wgsl` loads per-instance `(ambient, directed, dir, grad)` indexed by
    /// `MeshTag`. Returns `None` when `template` cannot use instanced lightgrid (e.g. unlit,
    /// fullbright, lightmapped, or uses `MeshTag` for `rgbGen`/`alphaGen entity`), letting
    /// callers fall back to [`Self::q3_variant`].
    pub fn q3_instanced_variant(
        &mut self,
        template: &Handle<Q3EnhancedMaterial>,
        materials: &mut Assets<Q3EnhancedMaterial>,
        animations: &mut Q3MaterialAnimations,
    ) -> Option<Handle<Q3EnhancedMaterial>> {
        if let Some(handle) = self.q3_instanced_variants.get(&template.id()) {
            return Some(handle.clone());
        }
        let source = materials.get(template)?;
        if !q3_supports_instanced_lightgrid(source) {
            return None;
        }
        let mut variant = source.clone();
        let params = &mut variant.extension.params;
        params.exp_info.x |= Q3_EXP_DIR_LIGHTGRID;
        params.exp_lg_ambient = Vec4::new(0.25, 0.25, 0.25, 1.0);
        params.exp_lg_directed = Vec4::new(0.25, 0.25, 0.25, params.exp_lg_directed.w);
        params.exp_lg_dir = Vec4::new(0.0, 1.0, 0.0, 1.0);
        params.exp_lg_grad = Vec4::ZERO;
        variant.extension.deluxemap_texture = Some(Self::LIGHTGRID_TABLE_TEXTURE_HANDLE);
        let handle = materials.add(variant);
        animations.clone_entry(template, &handle);
        if let Some((name, _)) = self.q3_sources.get(&template.id()) {
            let name = name.clone();
            self.q3_sources.insert(handle.id(), (name, None));
        }
        self.q3_instanced_variants
            .insert(template.id(), handle.clone());
        Some(handle)
    }

    /// Returns the 1-based per-instance lightgrid table slot currently assigned to `root`, if any.
    #[must_use]
    pub fn lightgrid_slot_for(&self, root: Entity) -> Option<u16> {
        self.lightgrid_entity_slots.get(&root).copied()
    }

    /// Number of dynamic roots currently holding a slot in [`Self::LIGHTGRID_TABLE_TEXTURE_HANDLE`].
    #[must_use]
    pub fn active_lightgrid_slot_count(&self) -> usize {
        self.lightgrid_entity_slots.len()
    }

    /// Number of cached single-per-template instanced lightgrid materials.
    #[must_use]
    pub fn instanced_variant_count(&self) -> usize {
        self.q3_instanced_variants.len()
    }

    /// Allocates (or returns the existing) 1-based slot index (`1..1024`) for `root`, or `None`
    /// if all 1,023 slots are currently occupied.
    fn allocate_lightgrid_slot(&mut self, root: Entity) -> Option<u16> {
        if let Some(&slot) = self.lightgrid_entity_slots.get(&root) {
            return Some(slot);
        }
        let slot = if let Some(reused) = self.lightgrid_free_slots.pop() {
            reused
        } else {
            let next = self.lightgrid_next_slot.max(1);
            if usize::from(next) >= Self::LIGHTGRID_TABLE_MAX_SLOTS {
                return None;
            }
            self.lightgrid_next_slot = next + 1;
            next
        };
        let idx = usize::from(slot);
        if self.lightgrid_slot_owners.len() <= idx {
            self.lightgrid_slot_owners.resize(idx + 1, None);
        }
        self.lightgrid_slot_owners[idx] = Some(root);
        self.lightgrid_entity_slots.insert(root, slot);
        Some(slot)
    }

    /// Writes `root`'s directional lightgrid irradiance into its slot in the shared `64×64`
    /// `Rgba16Float` instance table, allocating a slot on first use. Returns `None` only if
    /// all 1,023 slots are simultaneously live.
    pub fn upsert_lightgrid_slot(
        &mut self,
        root: Entity,
        ambient: Vec3,
        directed: Vec3,
        dir_bevy: Vec3,
        grad_bevy: Vec3,
        hull_radius: f32,
    ) -> Option<u16> {
        let slot = self.allocate_lightgrid_slot(root)?;
        if self.lightgrid_table_bytes.len() != Self::LIGHTGRID_TABLE_BYTES_LEN {
            self.lightgrid_table_bytes
                .resize(Self::LIGHTGRID_TABLE_BYTES_LEN, 0);
        }
        let base_texel = usize::from(slot) * 4;
        let dir = dir_bevy.normalize_or(Vec3::Y);
        write_lg_texel(
            &mut self.lightgrid_table_bytes,
            base_texel,
            [ambient.x, ambient.y, ambient.z, 1.0],
        );
        write_lg_texel(
            &mut self.lightgrid_table_bytes,
            base_texel + 1,
            [directed.x, directed.y, directed.z, 0.0],
        );
        write_lg_texel(
            &mut self.lightgrid_table_bytes,
            base_texel + 2,
            [dir.x, dir.y, dir.z, 0.0],
        );
        write_lg_texel(
            &mut self.lightgrid_table_bytes,
            base_texel + 3,
            [grad_bevy.x, grad_bevy.y, grad_bevy.z, hull_radius],
        );
        let row = usize::from(slot) / 16;
        if row < Self::LIGHTGRID_TABLE_HEIGHT as usize {
            self.lightgrid_dirty_rows |= 1u64 << row;
        }
        self.lightgrid_table_dirty = true;
        Some(slot)
    }

    /// Returns slots owned by despawned entities back to the free list so long matches never
    /// exhaust the 1,023-slot instance table.
    pub fn reclaim_dead_lightgrid_slots(&mut self, mut is_alive: impl FnMut(Entity) -> bool) {
        for (idx, owner_slot) in self.lightgrid_slot_owners.iter_mut().enumerate().skip(1) {
            if let Some(entity) = *owner_slot
                && !is_alive(entity)
            {
                *owner_slot = None;
                self.lightgrid_entity_slots.remove(&entity);
                self.lightgrid_free_slots.push(idx as u16);
            }
        }
    }

    /// Returns `true` when [`Self::lightgrid_table_bytes`] has unuploaded edits.
    #[must_use]
    pub const fn is_lightgrid_table_dirty(&self) -> bool {
        self.lightgrid_table_dirty
    }

    fn stage_lightgrid_dirty_rows(&mut self) {
        self.lightgrid_staged_runs.clear();
        self.lightgrid_staged_bytes.clear();
        let mut run_start: Option<u32> = None;
        for row in 0..Self::LIGHTGRID_TABLE_HEIGHT {
            let is_dirty = (self.lightgrid_dirty_rows & (1u64 << row)) != 0;
            match (run_start, is_dirty) {
                (None, true) => run_start = Some(row),
                (Some(start), false) => {
                    let count = row - start;
                    let byte_off = self.lightgrid_staged_bytes.len();
                    let src_start = (start as usize) * Self::LIGHTGRID_TABLE_ROW_BYTES;
                    let src_end = (row as usize) * Self::LIGHTGRID_TABLE_ROW_BYTES;
                    self.lightgrid_staged_bytes
                        .extend_from_slice(&self.lightgrid_table_bytes[src_start..src_end]);
                    self.lightgrid_staged_runs.push((start, count, byte_off));
                    run_start = None;
                }
                _ => {}
            }
        }
        if let Some(start) = run_start {
            let count = Self::LIGHTGRID_TABLE_HEIGHT - start;
            let byte_off = self.lightgrid_staged_bytes.len();
            let src_start = (start as usize) * Self::LIGHTGRID_TABLE_ROW_BYTES;
            let src_end = (Self::LIGHTGRID_TABLE_HEIGHT as usize) * Self::LIGHTGRID_TABLE_ROW_BYTES;
            self.lightgrid_staged_bytes
                .extend_from_slice(&self.lightgrid_table_bytes[src_start..src_end]);
            self.lightgrid_staged_runs.push((start, count, byte_off));
        }
        self.lightgrid_dirty_rows = 0;
        self.lightgrid_table_dirty = false;
        if !self.lightgrid_staged_runs.is_empty() {
            self.lightgrid_staged_generation = self.lightgrid_staged_generation.wrapping_add(1);
        }
    }

    /// Uploads dirty per-instance lightgrid table edits into [`Self::LIGHTGRID_TABLE_TEXTURE_HANDLE`]
    /// (staging only dirty rows for `render_queue.write_texture` once registered, or copying into
    /// `Assets<Image>` in headless tests).
    pub fn flush_lightgrid_table_image(&mut self, images: Option<&mut Assets<Image>>) {
        if !self.lightgrid_table_dirty
            || self.lightgrid_table_bytes.len() != Self::LIGHTGRID_TABLE_BYTES_LEN
        {
            return;
        }
        let Some(images) = images else {
            return;
        };
        if !images.contains(&Self::LIGHTGRID_TABLE_TEXTURE_HANDLE) {
            self.lightgrid_table_dirty = false;
            self.lightgrid_dirty_rows = 0;
            let image = Self::build_lightgrid_table_image(self.lightgrid_table_bytes.clone());
            let _ = images.insert(&Self::LIGHTGRID_TABLE_TEXTURE_HANDLE, image);
            return;
        }
        if self.lightgrid_use_gpu_queue {
            self.stage_lightgrid_dirty_rows();
            return;
        }
        self.lightgrid_table_dirty = false;
        self.lightgrid_dirty_rows = 0;
        if let Some(mut image) = images.get_mut(&Self::LIGHTGRID_TABLE_TEXTURE_HANDLE)
            && let Some(data) = image.data.as_mut()
            && data.len() == Self::LIGHTGRID_TABLE_BYTES_LEN
        {
            data.copy_from_slice(&self.lightgrid_table_bytes);
        } else {
            let image = Self::build_lightgrid_table_image(self.lightgrid_table_bytes.clone());
            let _ = images.insert(&Self::LIGHTGRID_TABLE_TEXTURE_HANDLE, image);
        }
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

    /// Shared "ERROR" billboard quad + material for models that failed to load (see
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
        self.q3_instanced_variants.retain(|_, h| in_use(h));
        self.standard_variants.retain(|_, h| in_use(h));
        self.remap_templates.retain(in_use);
        let live: HashSet<AssetId<Q3EnhancedMaterial>> = self
            .q3_templates
            .values()
            .chain(self.q3_variants.values())
            .chain(self.q3_instanced_variants.values())
            .chain(self.remap_templates.iter())
            .map(Handle::id)
            .collect();
        self.q3_sources.retain(|id, _| live.contains(id));
        self.prune_threshold =
            (self.variant_count() + Self::VARIANT_SOFT_LIMIT / 2).max(Self::VARIANT_SOFT_LIMIT);
    }

    /// Drops every cached handle (map change / disconnect).
    pub fn clear(&mut self) {
        let use_gpu_queue = self.lightgrid_use_gpu_queue;
        let staged_generation = self.lightgrid_staged_generation;
        *self = Self::default();
        self.lightgrid_use_gpu_queue = use_gpu_queue;
        self.lightgrid_staged_generation = staged_generation;
    }
}

/// Registers the initial `64×64` `Rgba16Float` per-instance lightgrid table texture under
/// [`ModelMaterialCache::LIGHTGRID_TABLE_TEXTURE_HANDLE`] so `GpuImage` is created once at startup.
pub fn register_lightgrid_table_texture(app: &mut App) {
    if let Some(mut images) = app.world_mut().get_resource_mut::<Assets<Image>>() {
        let _ = images.insert(
            &ModelMaterialCache::LIGHTGRID_TABLE_TEXTURE_HANDLE,
            ModelMaterialCache::build_lightgrid_table_image(vec![
                0u8;
                ModelMaterialCache::LIGHTGRID_TABLE_BYTES_LEN
            ]),
        );
    }
}

#[cfg(test)]
mod instanced_tests {
    use super::*;

    fn decode_slot(image: &Image, slot: u16) -> [Vec4; 4] {
        let data = image.data.as_ref().expect("lightgrid table bytes");
        let base_texel = usize::from(slot) * 4;
        std::array::from_fn(|t| {
            let off = (base_texel + t) * 8;
            let ch = |i: usize| {
                let bits = u16::from_le_bytes([data[off + i * 2], data[off + i * 2 + 1]]);
                super::super::sync::f16_bits_to_f32(bits)
            };
            Vec4::new(ch(0), ch(1), ch(2), ch(3))
        })
    }

    #[test]
    fn instanced_lightgrid_variant_shares_one_material_and_round_trips_table_slots() {
        let mut q3 = Assets::<Q3EnhancedMaterial>::default();
        let mut images = Assets::<Image>::default();
        let mut anims = Q3MaterialAnimations::default();
        let mut cache = ModelMaterialCache::default();

        let template = q3.add(Q3EnhancedMaterial::default());
        cache.insert_q3_template("models/players/soldier/body", template.clone());

        let inst_a = cache
            .q3_instanced_variant(&template, &mut q3, &mut anims)
            .expect("lit Q3 template supports instanced lightgrid");
        let inst_b = cache
            .q3_instanced_variant(&template, &mut q3, &mut anims)
            .expect("second lookup reuses same instanced handle");
        assert_eq!(inst_a, inst_b);
        assert_ne!(inst_a, template);
        assert_eq!(cache.variant_count(), 0);
        assert_eq!(cache.instanced_variant_count(), 1);
        assert_eq!(
            cache.q3_source(inst_a.id()),
            Some(("models/players/soldier/body", None))
        );

        let mat = q3.get(&inst_a).expect("instanced material");
        assert_ne!(mat.extension.params.exp_info.x & Q3_EXP_DIR_LIGHTGRID, 0);
        assert_eq!(mat.extension.params.exp_lg_dir.w, 1.0);
        assert_eq!(
            mat.extension.deluxemap_texture,
            Some(ModelMaterialCache::LIGHTGRID_TABLE_TEXTURE_HANDLE)
        );

        // Entity-colour shaders keep MeshTag for shaderRGBA and fall back cleanly.
        let mut ent_mat = Q3EnhancedMaterial::default();
        ent_mat.extension.params.stage_ext[0].modes.x = Q3_EXT_RGB_ENTITY;
        let ent_template = q3.add(ent_mat);
        assert!(
            cache
                .q3_instanced_variant(&ent_template, &mut q3, &mut anims)
                .is_none()
        );

        // Allocate slots, flush into the shared Rgba16Float table, and reclaim dead entities.
        let mut world = World::new();
        let e1 = world.spawn_empty().id();
        let e2 = world.spawn_empty().id();
        let e3 = world.spawn_empty().id();

        let s1 = cache
            .upsert_lightgrid_slot(
                e1,
                Vec3::new(0.2, 0.25, 0.3),
                Vec3::new(0.8, 0.7, 0.5),
                Vec3::new(0.0, 1.0, 0.0),
                Vec3::ZERO,
                0.0,
            )
            .expect("slot 1");
        let s2 = cache
            .upsert_lightgrid_slot(
                e2,
                Vec3::new(0.05, 0.06, 0.07),
                Vec3::new(0.1, 0.12, 0.14),
                Vec3::new(1.0, 0.0, 0.0),
                Vec3::new(0.002, 0.0, -0.001),
                128.0,
            )
            .expect("slot 2");
        assert_ne!(s1, s2);
        assert!(s1 > 0 && s2 > 0);

        cache.flush_lightgrid_table_image(Some(&mut images));
        let img = images
            .get(&ModelMaterialCache::LIGHTGRID_TABLE_TEXTURE_HANDLE)
            .expect("table image");
        assert_eq!(
            img.texture_descriptor.size.width,
            ModelMaterialCache::LIGHTGRID_TABLE_WIDTH
        );
        assert_eq!(
            img.texture_descriptor.size.height,
            ModelMaterialCache::LIGHTGRID_TABLE_HEIGHT
        );
        let d1 = decode_slot(img, s1);
        assert!((d1[0].truncate() - Vec3::new(0.2, 0.25, 0.3)).length() < 2e-3);
        assert_eq!(d1[0].w, 1.0);
        assert!((d1[1].truncate() - Vec3::new(0.8, 0.7, 0.5)).length() < 2e-3);
        assert!((d1[2].truncate() - Vec3::Y).length() < 2e-3);

        let d2 = decode_slot(img, s2);
        assert!((d2[3].w - 128.0).abs() < 1e-2);

        // Reclaiming despawned entity e1 recycles its slot for e3.
        cache.reclaim_dead_lightgrid_slots(|e| e != e1);
        assert_eq!(cache.lightgrid_slot_for(e1), None);
        let s3 = cache
            .upsert_lightgrid_slot(
                e3,
                Vec3::splat(0.4),
                Vec3::splat(0.5),
                Vec3::Y,
                Vec3::ZERO,
                0.0,
            )
            .expect("reused slot");
        assert_eq!(s3, s1);
        assert!(Q3_ENHANCED_SHADER_SOURCE.contains("fn q3_load_lightgrid("));
    }
}
