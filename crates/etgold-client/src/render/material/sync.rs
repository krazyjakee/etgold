//! Per-frame material updates: shared scene-global texture, preset changes and CPU animations.

use bevy::asset::{AssetId, RenderAssetUsages};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat, TextureUsages};

use super::*;
use crate::render::fog::GlobalFogState;
use crate::render::image_quality::RenderCvarState;
use crate::render::lighting::f32_to_f16_bits;
use crate::render::night::NightLighting;
use crate::render::presets::RenderSettings;

/// Byte stride of one `Rgba16Float` pixel (`4 × 2` bytes).
const SCENE_TEX_BYTES_PER_PIXEL: usize = 8;

/// First column of the `64×1` shared scene texture storing `ceiling_bounds` (cols `50..52`,
/// right after the 2 header cols and `8 × 6 = 48` fog-volume cols).
const Q3_SCENE_CEILING_COL: usize = 50;

/// Exact power-of-two scale applied to `inv_world_width` / `inv_world_depth` before splitting
/// into double-`f16` so large 49k–65k worlds stay in normal `f16` range with ~21-bit precision.
const Q3_SCENE_CEILING_INV_SPAN_SCALE: f32 = 4096.0;

/// Decode an IEEE 754 binary16 (`f16`) bit pattern back into `f32`.
#[must_use]
pub(super) fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = u32::from(bits & 0x8000) << 16;
    let exp = u32::from((bits >> 10) & 0x1F);
    let mant = u32::from(bits & 0x03FF);
    let f32_bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut m = mant;
            let mut e: i32 = -14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            m &= 0x03FF;
            sign | (((e + 127) as u32) << 23) | (m << 13)
        }
    } else if exp == 31 {
        sign | 0x7F80_0000 | (mant << 13)
    } else {
        sign | ((exp + 112) << 23) | (mant << 13)
    };
    f32::from_bits(f32_bits)
}

/// Split a finite `f32` in `[-65504, 65504]` into a double-`f16` `(hi, lo)` pair whose sum
/// reconstructs `value` to ~21 bits of mantissa precision on the GPU.
#[must_use]
fn f32_to_f16_pair(value: f32) -> (u16, u16) {
    let clamped = if value.is_finite() {
        value.clamp(-65_504.0, 65_504.0)
    } else {
        0.0
    };
    let hi_bits = f32_to_f16_bits(clamped);
    let hi = f16_bits_to_f32(hi_bits);
    let lo_bits = f32_to_f16_bits(clamped - hi);
    (hi_bits, lo_bits)
}

#[inline]
fn write_f16_rgba(dst: &mut [u8], col: usize, channels: [u16; 4]) {
    let off = col * SCENE_TEX_BYTES_PER_PIXEL;
    for (i, bits) in channels.into_iter().enumerate() {
        let le = bits.to_le_bytes();
        dst[off + i * 2] = le[0];
        dst[off + i * 2 + 1] = le[1];
    }
}

#[inline]
fn sanitize_f16(value: f32) -> u16 {
    if value.is_finite() {
        f32_to_f16_bits(value.clamp(-65_504.0, 65_504.0))
    } else {
        0
    }
}

#[inline]
fn write_ceiling_bounds_cols(dst: &mut [u8], bounds: Vec4) {
    let (ox_hi, ox_lo) = f32_to_f16_pair(bounds.x);
    let (oz_hi, oz_lo) = f32_to_f16_pair(bounds.y);
    let (iw_hi, iw_lo) = f32_to_f16_pair(bounds.z * Q3_SCENE_CEILING_INV_SPAN_SCALE);
    let (id_hi, id_lo) = f32_to_f16_pair(bounds.w * Q3_SCENE_CEILING_INV_SPAN_SCALE);
    write_f16_rgba(dst, Q3_SCENE_CEILING_COL, [ox_hi, ox_lo, oz_hi, oz_lo]);
    write_f16_rgba(dst, Q3_SCENE_CEILING_COL + 1, [iw_hi, iw_lo, id_hi, id_lo]);
}

/// Staging buffer for in-place `render_queue.write_texture` uploads into
/// [`Q3_GLOBAL_SCENE_TEXTURE_HANDLE`], avoiding `Assets<Image>::get_mut` re-extraction churn.
#[derive(Resource, Debug)]
pub struct Q3GlobalSceneTextureStaging {
    bytes: Vec<u8>,
    generation: u64,
    use_gpu_queue: bool,
}

impl Default for Q3GlobalSceneTextureStaging {
    fn default() -> Self {
        Self {
            bytes: Q3SharedUniforms::default().encode_scene_texture_bytes(),
            generation: 0,
            use_gpu_queue: false,
        }
    }
}

impl Q3GlobalSceneTextureStaging {
    /// Enables or disables the `RenderApp` `render_queue.write_texture` upload path.
    pub(crate) fn set_use_gpu_queue(&mut self, enabled: bool) {
        self.use_gpu_queue = enabled;
    }

    #[inline]
    pub(crate) const fn is_gpu_queue_enabled(&self) -> bool {
        self.use_gpu_queue
    }

    fn stage_full(&mut self, bytes: Vec<u8>) {
        self.bytes = bytes;
        self.generation = self.generation.wrapping_add(1);
    }

    fn patch_ceiling_bounds(&mut self, bounds: Vec4) {
        let min_len = (Q3_SCENE_CEILING_COL + 2) * SCENE_TEX_BYTES_PER_PIXEL;
        if self.bytes.len() >= min_len {
            write_ceiling_bounds_cols(&mut self.bytes, bounds);
            self.generation = self.generation.wrapping_add(1);
        }
    }

    /// Latest staged generation and 512-byte texture payload for `ExtractSchedule`.
    #[must_use]
    pub(crate) fn staged(&self) -> (u64, &[u8]) {
        (self.generation, &self.bytes)
    }
}

/// Patches the `ceiling_bounds` columns (`50..52`) of [`Q3_GLOBAL_SCENE_TEXTURE_HANDLE`] in-place
/// so `q3_enhanced.wgsl::q3_ceiling_taps` observes recentered `.egw` sky-ceiling bounds on the
/// exact frame the ceiling texture pixels update, with zero per-material writes.
pub(crate) fn write_q3_global_scene_ceiling_bounds(images: &mut Assets<Image>, bounds: Vec4) {
    let min_len = (Q3_SCENE_CEILING_COL + 2) * SCENE_TEX_BYTES_PER_PIXEL;
    if let Some(mut image) = images.get_mut(&Q3_GLOBAL_SCENE_TEXTURE_HANDLE)
        && let Some(bytes) = image.data.as_mut()
        && bytes.len() >= min_len
    {
        write_ceiling_bounds_cols(bytes, bounds);
    }
}

/// Queue-aware variant of [`write_q3_global_scene_ceiling_bounds`] that stages cols `50..52` for
/// `render_queue.write_texture` when `RenderApp` is active instead of mutating `Assets<Image>`.
pub(crate) fn write_q3_global_scene_ceiling_bounds_staged(
    images: &mut Assets<Image>,
    staging: Option<&mut Q3GlobalSceneTextureStaging>,
    bounds: Vec4,
) {
    if images.contains(&Q3_GLOBAL_SCENE_TEXTURE_HANDLE)
        && let Some(staging) = staging
        && staging.is_gpu_queue_enabled()
    {
        staging.patch_ceiling_bounds(bounds);
        return;
    }
    write_q3_global_scene_ceiling_bounds(images, bounds);
}

/// Map- / view-global state shared by every [`Q3EnhancedMaterial`] via the single `64×1`
/// `Rgba16Float` texture at [`Q3_GLOBAL_SCENE_TEXTURE_HANDLE`]: localized BSP fog volumes,
/// `r_overBrightBits` display gain, camera submersion medium and water surface
/// elevation, night lighting amount, global rain wetness scaling, and active `SkyCeilingMap`
/// world bounds.
#[derive(Debug, Clone, PartialEq)]
pub struct Q3SharedUniforms {
    /// Packed localized fog volumes (`<= Q3_MAX_FOG_VOLUMES`).
    pub fog_volumes: Vec<Q3FogVolumeUniform>,
    /// `tr.overbrightBits` (`r_overBrightBits`, `0..=2`).
    pub overbright_bits: f32,
    /// Camera submersion medium shader code (`0` = air, `1` = water, `2` = slime, `3` = lava).
    pub underwater_medium: u32,
    /// Bevy-space Y elevation of the liquid surface above a submerged camera.
    pub water_surface_y: f32,
    /// Non-zero when [`Self::water_surface_y`] is valid.
    pub water_surface_valid: u32,
    /// Night lighting amount (`0..=65535` fixed point).
    pub night_q: u32,
    /// Global rain wetness scalar (`1.0` = nominal).
    pub wetness_scale: f32,
    /// Active `SkyCeilingMap` bounds `(origin_x, origin_z, inv_world_width, inv_world_depth)`
    /// (`Vec4::ZERO` when no valid ceiling map is active).
    pub ceiling_bounds: Vec4,
}

impl Default for Q3SharedUniforms {
    fn default() -> Self {
        Self {
            fog_volumes: Vec::new(),
            overbright_bits: 0.0,
            underwater_medium: 0,
            water_surface_y: 0.0,
            water_surface_valid: 0,
            night_q: 0,
            wetness_scale: 1.0,
            ceiling_bounds: Vec4::ZERO,
        }
    }
}

impl Q3SharedUniforms {
    /// Whether any localized BSP fog volumes are currently active.
    #[must_use]
    pub fn has_fog_volumes(&self) -> bool {
        !self.fog_volumes.is_empty()
    }

    /// Value of [`Q3EnhancedUniform::fog_volumes_active`] for a material with `flags`.
    #[must_use]
    pub fn fog_volumes_active_for(&self, flags: u32) -> u32 {
        u32::from((flags & Q3_FLAG_FOG_PASS) != 0 && self.has_fog_volumes())
    }

    /// Packs the shared scene-global state into `64 × 1` `Rgba16Float` little-endian texel bytes
    /// matching `q3_scene_header0`, `q3_scene_header1`, and `q3_scene_fog_volume` in
    /// `q3_enhanced.wgsl`:
    ///
    /// - Col 0: `(night, overbright_bits, underwater_medium, fog_volume_count)`
    /// - Col 1: `(water_surface_y_hi, water_surface_y_lo, water_surface_valid, wetness_scale)`
    /// - Cols `2 + i*6 .. 2 + (i+1)*6` for `i < fog_volume_count`:
    ///   - `+0`: `(mins.x_hi, mins.y_hi, mins.z_hi, tc_scale_hi)`
    ///   - `+1`: `(mins.x_lo, mins.y_lo, mins.z_lo, tc_scale_lo)`
    ///   - `+2`: `(maxs.x_hi, maxs.y_hi, maxs.z_hi, has_surface)`
    ///   - `+3`: `(maxs.x_lo, maxs.y_lo, maxs.z_lo, surface.w_lo)`
    ///   - `+4`: `(surface.x, surface.y, surface.z, surface.w_hi)`
    ///   - `+5`: `(color.r, color.g, color.b, 1.0)`
    /// - Cols `50..52`: `SkyCeilingMap` bounds (double-`f16` for sub-unit precision on 49k worlds):
    ///   - `50`: `(origin_x_hi, origin_x_lo, origin_z_hi, origin_z_lo)`
    ///   - `51`: `(inv_world_width_hi, inv_world_width_lo, inv_world_depth_hi, inv_world_depth_lo)`
    ///     scaled by `4096.0`
    #[must_use]
    pub fn encode_scene_texture_bytes(&self) -> Vec<u8> {
        let width = Q3_GLOBAL_SCENE_TEX_WIDTH as usize;
        let mut bytes = vec![0u8; width * SCENE_TEX_BYTES_PER_PIXEL];
        let count = self.fog_volumes.len().min(Q3_MAX_FOG_VOLUMES);
        let night = (self.night_q as f32 / 65_535.0).clamp(0.0, 1.0);
        let row0 = [
            sanitize_f16(night),
            sanitize_f16(self.overbright_bits),
            sanitize_f16(self.underwater_medium as f32),
            sanitize_f16(count as f32),
        ];
        write_f16_rgba(&mut bytes, 0, row0);
        let (wy_hi, wy_lo) = f32_to_f16_pair(self.water_surface_y);
        let wy_valid = f32::from(self.water_surface_valid != 0);
        let row1 = [
            wy_hi,
            wy_lo,
            sanitize_f16(wy_valid),
            sanitize_f16(self.wetness_scale),
        ];
        write_f16_rgba(&mut bytes, 1, row1);
        for (i, v) in self.fog_volumes.iter().take(count).enumerate() {
            let base = 2 + i * 6;
            let (min_x_hi, min_x_lo) = f32_to_f16_pair(v.mins.x);
            let (min_y_hi, min_y_lo) = f32_to_f16_pair(v.mins.y);
            let (min_z_hi, min_z_lo) = f32_to_f16_pair(v.mins.z);
            let (tc_hi, tc_lo) = f32_to_f16_pair(v.mins.w);
            let (max_x_hi, max_x_lo) = f32_to_f16_pair(v.maxs.x);
            let (max_y_hi, max_y_lo) = f32_to_f16_pair(v.maxs.y);
            let (max_z_hi, max_z_lo) = f32_to_f16_pair(v.maxs.z);
            let (sw_hi, sw_lo) = f32_to_f16_pair(v.surface.w);
            let rows = [
                [min_x_hi, min_y_hi, min_z_hi, tc_hi],
                [min_x_lo, min_y_lo, min_z_lo, tc_lo],
                [max_x_hi, max_y_hi, max_z_hi, sanitize_f16(v.maxs.w)],
                [max_x_lo, max_y_lo, max_z_lo, sw_lo],
                [
                    sanitize_f16(v.surface.x),
                    sanitize_f16(v.surface.y),
                    sanitize_f16(v.surface.z),
                    sw_hi,
                ],
                [
                    sanitize_f16(v.color.x),
                    sanitize_f16(v.color.y),
                    sanitize_f16(v.color.z),
                    sanitize_f16(v.color.w),
                ],
            ];
            for (offset, row) in rows.into_iter().enumerate() {
                write_f16_rgba(&mut bytes, base + offset, row);
            }
        }
        write_ceiling_bounds_cols(&mut bytes, self.ceiling_bounds);
        bytes
    }
}

/// Builds the `64×1` `Rgba16Float` GPU [`Image`] backing [`Q3_GLOBAL_SCENE_TEXTURE_HANDLE`].
#[must_use]
pub fn build_q3_global_scene_image(shared: &Q3SharedUniforms) -> Image {
    let mut image = Image::new(
        Extent3d {
            width: Q3_GLOBAL_SCENE_TEX_WIDTH,
            height: 1,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        shared.encode_scene_texture_bytes(),
        TextureFormat::Rgba16Float,
        RenderAssetUsages::all(),
    );
    image.texture_descriptor.usage = TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST;
    image
}

/// Registers the initial shared scene-global texture under [`Q3_GLOBAL_SCENE_TEXTURE_HANDLE`] so
/// every [`Q3EnhancedMaterial`] binds a valid `64×1` `Rgba16Float` image from frame 0.
pub fn register_q3_global_scene_texture(app: &mut App) {
    if let Some(mut images) = app.world_mut().get_resource_mut::<Assets<Image>>() {
        let _ = images.insert(
            &Q3_GLOBAL_SCENE_TEXTURE_HANDLE,
            build_q3_global_scene_image(&Q3SharedUniforms::default()),
        );
    }
}

/// [`update_q3_materials_system`] bookkeeping of [`Q3SharedUniforms`].
#[derive(Debug, Default)]
pub struct Q3SharedUniformSync {
    shared: Q3SharedUniforms,
    /// Set when [`Q3SharedUniforms::night_q`] or [`Q3SharedUniforms::ceiling_bounds`] changed
    /// since the last [`sync_shared_uniforms_with_staging`].
    scene_dirty: bool,
    initialized: bool,
    /// Whether `Q3_FLAG_FOG_PASS` materials currently carry `fog_volumes_active = 1`.
    has_fog_volumes_synced: bool,
    scratch: Vec<AssetId<Q3EnhancedMaterial>>,
}

#[cfg(test)]
pub(super) fn sync_shared_uniforms(
    sync: &mut Q3SharedUniformSync,
    fog: Option<&GlobalFogState>,
    render_cvars: Option<&RenderCvarState>,
    materials: &mut Assets<Q3EnhancedMaterial>,
    images: Option<&mut Assets<Image>>,
) {
    sync_shared_uniforms_with_staging(sync, fog, render_cvars, materials, images, None);
}

/// Refreshes the single shared scene-global texture ([`Q3_GLOBAL_SCENE_TEXTURE_HANDLE`]) from
/// fog / render cvar / night state.
///
/// Water transitions, swimming depth updates, night fades, overbright adjustments, and wetness
/// updates write only the 512-byte shared `Rgba16Float` texture in-place (zero material `get_mut`
/// calls and zero bind group rebuilds). Per-material `fog_volumes_active` is touched only when a
/// map transitions between zero and non-zero localized fog volumes so
/// [`Q3EnhancedKey::FOG_VOLUMES`] keeps non-fog-volume maps on the lean shader permutation.
fn sync_shared_uniforms_with_staging(
    sync: &mut Q3SharedUniformSync,
    fog: Option<&GlobalFogState>,
    render_cvars: Option<&RenderCvarState>,
    materials: &mut Assets<Q3EnhancedMaterial>,
    images: Option<&mut Assets<Image>>,
    staging: Option<&mut Q3GlobalSceneTextureStaging>,
) {
    let mut changed = std::mem::take(&mut sync.scene_dirty);
    // `r_wolffog 0` skips `RB_FogPass`.
    let wolf_fog = render_cvars.is_none_or(|c| c.wolf_fog);
    let volumes = fog
        .filter(|_| wolf_fog)
        .map_or_else(Vec::new, |f| q3_fog_volume_uniforms(&f.volumes));
    if volumes != sync.shared.fog_volumes {
        if let Some(f) = fog
            && f.volumes.len() > Q3_MAX_FOG_VOLUMES
        {
            tracing::warn!(
                volumes = f.volumes.len(),
                max = Q3_MAX_FOG_VOLUMES,
                "map has more localized fog volumes than materials project"
            );
        }
        sync.shared.fog_volumes = volumes;
        changed = true;
    }
    let bits = render_cvars.map_or(0.0, |c| c.brightness.clamped().overbright_bits as f32);
    if bits != sync.shared.overbright_bits {
        sync.shared.overbright_bits = bits;
        changed = true;
    }
    let underwater_medium = fog.map_or(0, |f| f.active_medium().shader_code());
    if underwater_medium != sync.shared.underwater_medium {
        sync.shared.underwater_medium = underwater_medium;
        changed = true;
    }
    let (water_surface_y, water_surface_valid) = match fog
        .filter(|f| f.underwater)
        .and_then(|f| f.water_surface_y)
        .filter(|y| y.is_finite())
    {
        Some(y) => (y, 1u32),
        None => (0.0, 0u32),
    };
    if water_surface_valid != sync.shared.water_surface_valid
        || (water_surface_valid != 0
            && water_surface_y.to_bits() != sync.shared.water_surface_y.to_bits())
    {
        sync.shared.water_surface_y = water_surface_y;
        sync.shared.water_surface_valid = water_surface_valid;
        changed = true;
    }

    let first_init = !sync.initialized;
    sync.initialized = true;

    if (changed || first_init)
        && let Some(images) = images
    {
        let bytes = sync.shared.encode_scene_texture_bytes();
        if !images.contains(&Q3_GLOBAL_SCENE_TEXTURE_HANDLE) {
            if let Some(st) = staging {
                st.bytes.clone_from(&bytes);
            }
            let _ = images.insert(
                &Q3_GLOBAL_SCENE_TEXTURE_HANDLE,
                build_q3_global_scene_image(&sync.shared),
            );
        } else if let Some(st) = staging
            && st.is_gpu_queue_enabled()
        {
            st.stage_full(bytes);
        } else if let Some(mut image) = images.get_mut(&Q3_GLOBAL_SCENE_TEXTURE_HANDLE) {
            image.data = Some(bytes);
        } else {
            let _ = images.insert(
                &Q3_GLOBAL_SCENE_TEXTURE_HANDLE,
                build_q3_global_scene_image(&sync.shared),
            );
        }
    }

    let has_volumes = sync.shared.has_fog_volumes();
    if has_volumes != sync.has_fog_volumes_synced || (first_init && has_volumes) {
        sync.has_fog_volumes_synced = has_volumes;
        sync.scratch.clear();
        sync.scratch.extend(
            materials
                .iter()
                .filter(|(_, m)| {
                    m.extension.params.fog_volumes_active
                        != sync.shared.fog_volumes_active_for(m.extension.params.flags)
                })
                .map(|(id, _)| id),
        );
        if !sync.scratch.is_empty() {
            tracing::debug!(
                materials = sync.scratch.len(),
                fog_volumes = sync.shared.fog_volumes.len(),
                "updated material fog-volume specialization flags"
            );
        }
        for id in sync.scratch.drain(..) {
            if let Some(mut material) = materials.get_mut(id) {
                let target = sync
                    .shared
                    .fog_volumes_active_for(material.extension.params.flags);
                material.extension.params.fog_volumes_active = target;
            }
        }
    }
}

/// Per-frame system updating CPU-evaluated `Q3EnhancedMaterial` animations (`animMap` frame
/// switches and `noise` waves) and synchronizing preset exposure/water-quality/grading changes
/// live. GPU-animated materials (`tcMod`, water, `sin`/`triangle`/`square`/`sawtooth` waves)
/// read `globals.time` directly in `q3_enhanced.wgsl` and require zero CPU mutations per frame.
/// Also keeps the shared scene-global texture ([`Q3_GLOBAL_SCENE_TEXTURE_HANDLE`]) in sync.
#[allow(clippy::too_many_arguments)]
pub fn update_q3_materials_system(
    (time, clock): (Res<Time>, Option<Res<crate::render::PresentationClock>>),
    settings: Res<RenderSettings>,
    fog: Option<Res<GlobalFogState>>,
    render_cvars: Option<Res<RenderCvarState>>,
    mut materials: ResMut<Assets<Q3EnhancedMaterial>>,
    (mut images, mut scene_staging): (
        Option<ResMut<Assets<Image>>>,
        Option<ResMut<Q3GlobalSceneTextureStaging>>,
    ),
    mut material_events: MessageReader<AssetEvent<Q3EnhancedMaterial>>,
    mut animations: ResMut<Q3MaterialAnimations>,
    mut scratch_ids: Local<Vec<AssetId<Q3EnhancedMaterial>>>,
    mut shared: Local<Q3SharedUniformSync>,
    (night, runtime): (
        Option<Res<NightLighting>>,
        Option<Res<crate::render::visual_lab::VisualLabRuntimeAssets>>,
    ),
) {
    let night_q = night.as_deref().map_or(0, |n| {
        (n.effective_amount().clamp(0.0, 1.0) * 65535.0).round() as u32
    });
    if night_q != shared.shared.night_q {
        shared.shared.night_q = night_q;
        shared.scene_dirty = true;
    }
    let ceiling_bounds = runtime
        .as_deref()
        .filter(|rt| rt.ceiling_valid)
        .map_or(Vec4::ZERO, |rt| rt.ceiling_bounds);
    if ceiling_bounds.to_array().map(f32::to_bits)
        != shared.shared.ceiling_bounds.to_array().map(f32::to_bits)
    {
        shared.shared.ceiling_bounds = ceiling_bounds;
        shared.scene_dirty = true;
    }
    let inputs_changed = !shared.initialized
        || shared.scene_dirty
        || fog.as_ref().is_some_and(|f| f.is_changed())
        || render_cvars.as_ref().is_some_and(|c| c.is_changed());
    scratch_ids.clear();
    for ev in material_events.read() {
        if let AssetEvent::Added { id } = ev {
            scratch_ids.push(*id);
        }
    }
    if inputs_changed {
        sync_shared_uniforms_with_staging(
            &mut shared,
            fog.as_deref(),
            render_cvars.as_deref(),
            &mut materials,
            images.as_deref_mut(),
            scene_staging.as_deref_mut(),
        );
    }
    if shared.shared.has_fog_volumes() && !scratch_ids.is_empty() {
        // O(delta): newly added `Q3_FLAG_FOG_PASS` materials pick up `Q3EnhancedKey::FOG_VOLUMES`.
        for id in scratch_ids.drain(..) {
            if let Some(m) = materials.get(id)
                && m.extension.params.fog_volumes_active
                    != shared
                        .shared
                        .fog_volumes_active_for(m.extension.params.flags)
                && let Some(mut mat) = materials.get_mut(id)
            {
                let target = shared
                    .shared
                    .fog_volumes_active_for(mat.extension.params.flags);
                mat.extension.params.fog_volumes_active = target;
            }
        }
    }
    let elapsed_f64 =
        crate::render::PresentationClock::resolve_elapsed_secs_f64(clock.as_deref(), &time);
    let elapsed_wave = wrap_shader_clock_f32(elapsed_f64);
    // `remapShader` targets run their stage clock from `globals.time - timeOffset`.
    let elapsed_wrapped =
        crate::render::PresentationClock::resolve_elapsed_secs_wrapped(clock.as_deref(), &time);
    if settings.is_changed() {
        let lightmap_exposure = settings.lightmap_exposure();
        let water_quality = settings.water_quality();

        scratch_ids.clear();
        for (id, material) in materials.iter() {
            let p = &material.extension.params;
            let want_flags = preset_shader_flags(p.flags, &settings);
            let want_transmission = water_transmission(
                (p.flags & Q3_FLAG_IS_WATER) != 0,
                material.base.alpha_mode,
                water_quality,
            );
            if p.runtime.y != 1.0
                || p.runtime.z != water_quality
                || p.light_params.x != lightmap_exposure
                || p.flags != want_flags
                || material.base.lightmap_exposure != lightmap_exposure
                || (material.base.specular_transmission - want_transmission).abs() > 1e-4
            {
                scratch_ids.push(id);
            }
        }
        for id in scratch_ids.drain(..) {
            if let Some(mut material) = materials.get_mut(id) {
                let want_transmission = water_transmission(
                    (material.extension.params.flags & Q3_FLAG_IS_WATER) != 0,
                    material.base.alpha_mode,
                    water_quality,
                );
                material.extension.params.runtime.y = 1.0;
                material.extension.params.runtime.z = water_quality;
                material.extension.params.light_params.x = lightmap_exposure;
                material.extension.params.flags =
                    preset_shader_flags(material.extension.params.flags, &settings);
                material.base.lightmap_exposure = lightmap_exposure;
                material.base.specular_transmission = want_transmission;
            }
        }
    }

    if animations.entries.is_empty() {
        return;
    }

    scratch_ids.clear();
    let mut anim_state_changed = false;
    for (&id, anim) in &mut animations.bypass_change_detection().entries {
        let Some(mat_ref) = materials.get(id) else {
            scratch_ids.push(id);
            continue;
        };
        let time_offset = mat_ref.extension.params.light_params.w;
        let (stage_time_f64, stage_wave_f32) = if time_offset == 0.0 || !time_offset.is_finite() {
            (elapsed_f64, elapsed_wave)
        } else {
            let shifted = elapsed_wrapped - time_offset;
            (f64::from(shifted), shifted)
        };

        let base_color = anim
            .base
            .has_cpu_wave()
            .then(|| anim.base.color_mod(stage_wave_f32));
        let base_color_changed =
            base_color.is_some_and(|c| c != mat_ref.extension.params.base_color_mod);
        let base_next_frame = anim
            .base
            .has_anim_map()
            .then(|| anim.base.frame_at_f64(stage_time_f64))
            .filter(|&f| f != anim.base.current_frame && f < anim.base.anim_frames.len());

        let mut layer_colors: [Option<Vec4>; Q3_MAX_STAGE_LAYERS] = [None; Q3_MAX_STAGE_LAYERS];
        let mut layer_frames: [Option<usize>; Q3_MAX_STAGE_LAYERS] = [None; Q3_MAX_STAGE_LAYERS];
        let mut any_layer_changed = false;

        for (index, layer) in anim.layers.iter().enumerate().take(Q3_MAX_STAGE_LAYERS) {
            if layer.has_cpu_wave() {
                let c = layer.color_mod(stage_wave_f32);
                if c != mat_ref.extension.params.layers[index].color {
                    layer_colors[index] = Some(c);
                    any_layer_changed = true;
                }
            }
            if layer.has_anim_map() {
                let f = layer.frame_at_f64(stage_time_f64);
                if f != layer.current_frame && f < layer.anim_frames.len() {
                    layer_frames[index] = Some(f);
                    any_layer_changed = true;
                }
            }
        }

        if !base_color_changed && base_next_frame.is_none() && !any_layer_changed {
            continue;
        }

        let Some(mut material) = materials.get_mut(id) else {
            continue;
        };
        if let Some(c) = base_color
            && base_color_changed
        {
            material.extension.params.base_color_mod = c;
        }
        if let Some(frame) = base_next_frame
            && let Some(handle) = anim.base.anim_frames.get(frame)
        {
            anim.base.current_frame = frame;
            anim_state_changed = true;
            material.base.base_color_texture = Some(handle.clone());
            if material.base.emissive_texture.is_some() {
                material.base.emissive_texture = Some(handle.clone());
            }
        }
        for (index, layer) in anim.layers.iter_mut().enumerate().take(Q3_MAX_STAGE_LAYERS) {
            if let Some(c) = layer_colors[index] {
                material.extension.params.layers[index].color = c;
            }
            if let Some(frame) = layer_frames[index]
                && let Some(handle) = layer.anim_frames.get(frame)
                && let Some(texture) = material.extension.layer_texture_mut(index)
            {
                layer.current_frame = frame;
                anim_state_changed = true;
                *texture = Some(handle.clone());
            }
        }
    }

    if !scratch_ids.is_empty() {
        let entries = &mut animations.bypass_change_detection().entries;
        for dead_id in scratch_ids.drain(..) {
            if entries.remove(&dead_id).is_some() {
                anim_state_changed = true;
            }
        }
    }
    if anim_state_changed {
        animations.set_changed();
    }
}
