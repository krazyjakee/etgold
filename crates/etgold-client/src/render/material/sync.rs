//! Per-frame synchronization of [`Q3SharedUniforms`] (fog volumes, overbright bits, underwater
//! medium), live preset changes, and CPU-driven `animMap` / noise-wave material animations.

use bevy::asset::AssetId;
use bevy::prelude::{Assets, DetectChangesMut, Res, ResMut, Time, Vec4};

use super::*;
use crate::render::presets::RenderSettings;

/// Map- / cvar-wide uniforms every [`Q3EnhancedMaterial`] carries: the localized fog volumes
///, the `r_overBrightBits` display gain, and the camera's active liquid medium.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Q3SharedUniforms {
    /// Packed fog volumes.
    pub fog_volumes: Vec<Q3FogVolumeUniform>,
    /// Generation of [`Self::fog_volumes`] (bumped on every change).
    pub fog_generation: u32,
    /// `tr.overbrightBits` (`r_overBrightBits`, `0..=2`).
    pub overbright_bits: f32,
    /// Camera submersion medium shader code (`0` = air, `1` = water, `2` = slime, `3` = lava).
    pub underwater_medium: u32,
}

impl Q3SharedUniforms {
    /// Whether any value differs from the stock defaults (no fog volumes, no overbright, air).
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.fog_volumes.is_empty() && self.overbright_bits == 0.0 && self.underwater_medium == 0
    }

    /// `fog_info` a material with `flags` should carry.
    #[must_use]
    pub fn fog_info_for(&self, flags: u32) -> UVec4 {
        if (flags & Q3_FLAG_FOG_PASS) != 0 && !self.fog_volumes.is_empty() {
            UVec4::new(
                self.fog_volumes.len() as u32,
                self.fog_generation,
                self.underwater_medium,
                0,
            )
        } else {
            UVec4::new(0, 0, self.underwater_medium, 0)
        }
    }

    /// Whether `params` is out of date.
    #[must_use]
    pub fn needs_update(&self, params: &Q3EnhancedUniform) -> bool {
        params.fog_info.truncate() != self.fog_info_for(params.flags).truncate()
            || params.light_params.z != self.overbright_bits
    }

    /// Writes the shared values into `params`, preserving any per-material water diagnostic mode
    /// in `fog_info.w`.
    pub fn apply(&self, params: &mut Q3EnhancedUniform) {
        let target_fog_info = self
            .fog_info_for(params.flags)
            .truncate()
            .extend(params.fog_info.w);
        if params.fog_info != target_fog_info {
            let volumes_changed =
                params.fog_info.x != target_fog_info.x || params.fog_info.y != target_fog_info.y;
            params.fog_info = target_fog_info;
            if volumes_changed {
                params.fog_volumes = [Q3FogVolumeUniform::default(); Q3_MAX_FOG_VOLUMES];
                if params.fog_info.x > 0 {
                    for (slot, volume) in params.fog_volumes.iter_mut().zip(&self.fog_volumes) {
                        *slot = *volume;
                    }
                }
            }
        }
        params.light_params.z = self.overbright_bits;
    }
}

/// [`update_q3_materials_system`] bookkeeping of [`Q3SharedUniforms`].
#[derive(Debug, Default)]
pub struct Q3SharedUniformSync {
    shared: Q3SharedUniforms,
    initialized: bool,
    last_len: usize,
    last_materials_tick: Option<bevy::ecs::change_detection::Tick>,
    scratch: Vec<AssetId<Q3EnhancedMaterial>>,
}

/// Brings every material up to date with the shared uniforms. Runs when fog/render cvars change
/// or when `Assets<Q3EnhancedMaterial>` was mutated (e.g. newly added map / model / remap
/// materials), and exits in O(1) with zero allocations on steady-state frames.
///
/// Returns `true` when the material table was scanned, `false` on the O(1) fast path.
pub(super) fn sync_shared_uniforms_inner(
    sync: &mut Q3SharedUniformSync,
    fog: Option<&crate::render::fog::GlobalFogState>,
    render_cvars: Option<&crate::render::image_quality::RenderCvarState>,
    inputs_changed: bool,
    materials_mutated: bool,
    materials: &mut Assets<Q3EnhancedMaterial>,
) -> bool {
    let mut changed = false;
    if !sync.initialized || inputs_changed {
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
            sync.shared.fog_generation = sync.shared.fog_generation.wrapping_add(1);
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
    }
    let len = materials.len();
    let len_changed = len != sync.last_len;
    if sync.initialized
        && !changed
        && (sync.shared.is_default() || (!materials_mutated && !len_changed))
    {
        sync.last_len = len;
        return false;
    }
    sync.initialized = true;
    sync.last_len = len;
    sync.scratch.clear();
    sync.scratch.extend(
        materials
            .iter()
            .filter(|(_, m)| sync.shared.needs_update(&m.extension.params))
            .map(|(id, _)| id),
    );
    if !sync.scratch.is_empty() {
        tracing::debug!(
            materials = sync.scratch.len(),
            fog_volumes = sync.shared.fog_volumes.len(),
            overbright_bits = sync.shared.overbright_bits,
            "synced shared material uniforms"
        );
    }
    for id in sync.scratch.drain(..) {
        if let Some(m) = materials.get(id)
            && sync.shared.needs_update(&m.extension.params)
            && let Some(mut material) = materials.get_mut(id)
        {
            sync.shared.apply(&mut material.extension.params);
        }
    }
    true
}

#[cfg(test)]
pub(super) fn sync_shared_uniforms(
    sync: &mut Q3SharedUniformSync,
    fog: Option<&crate::render::fog::GlobalFogState>,
    render_cvars: Option<&crate::render::image_quality::RenderCvarState>,
    materials: &mut Assets<Q3EnhancedMaterial>,
) {
    sync_shared_uniforms_inner(sync, fog, render_cvars, true, true, materials);
}

/// Per-frame system updating CPU-evaluated `Q3EnhancedMaterial` animations (`animMap` frame
/// switches and `noise` waves) and synchronizing preset exposure/water-quality/grading changes
/// live. GPU-animated materials (`tcMod`, water, `sin`/`triangle`/`square`/`sawtooth` waves)
/// read `globals.time` directly in `q3_enhanced.wgsl` and require zero CPU mutations per frame.
/// Also keeps the shared fog-volume / overbright uniforms ([`Q3SharedUniforms`]) in sync.
#[allow(clippy::too_many_arguments)]
pub fn update_q3_materials_system(
    time: Res<Time>,
    settings: Res<RenderSettings>,
    fog: Option<Res<crate::render::fog::GlobalFogState>>,
    render_cvars: Option<Res<crate::render::image_quality::RenderCvarState>>,
    mut materials: ResMut<Assets<Q3EnhancedMaterial>>,
    mut material_events: MessageReader<AssetEvent<Q3EnhancedMaterial>>,
    mut animations: ResMut<Q3MaterialAnimations>,
    mut scratch_ids: Local<Vec<AssetId<Q3EnhancedMaterial>>>,
    mut shared: Local<Q3SharedUniformSync>,
) {
    let inputs_changed = !shared.initialized
        || fog.as_ref().is_some_and(|f| f.is_changed())
        || render_cvars.as_ref().is_some_and(|c| c.is_changed());
    scratch_ids.clear();
    for ev in material_events.read() {
        if let AssetEvent::Added { id } = ev {
            scratch_ids.push(*id);
        }
    }
    if inputs_changed {
        sync_shared_uniforms_inner(
            &mut shared,
            fog.as_deref(),
            render_cvars.as_deref(),
            true,
            true,
            &mut materials,
        );
    } else if !shared.shared.is_default() && !scratch_ids.is_empty() {
        // O(delta): only newly added materials need the current shared fog / overbright uniforms.
        for id in scratch_ids.drain(..) {
            if let Some(m) = materials.get(id)
                && shared.shared.needs_update(&m.extension.params)
                && let Some(mut mat) = materials.get_mut(id)
            {
                shared.shared.apply(&mut mat.extension.params);
            }
        }
        shared.last_len = materials.len();
    } else {
        shared.last_len = materials.len();
    }
    let elapsed_f64 = time.elapsed_secs_f64();
    let elapsed_wave = wrap_shader_clock_f32(elapsed_f64);
    // `remapShader` targets run their stage clock from `globals.time - timeOffset`.
    let elapsed_wrapped = time.elapsed_secs_wrapped();
    if settings.is_changed() {
        let lightmap_exposure = settings.lightmap_exposure();
        let water_quality = settings.water_quality();

        scratch_ids.clear();
        for (id, material) in materials.iter() {
            let p = &material.extension.params;
            let want_flags = preset_shader_flags(p.flags, &settings);
            let want_transmission = if (p.flags & Q3_FLAG_IS_WATER) != 0
                && material.base.alpha_mode == AlphaMode::Blend
                && water_quality > 0.05
            {
                1.0
            } else {
                0.0
            };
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
                let want_transmission = if (material.extension.params.flags & Q3_FLAG_IS_WATER) != 0
                    && material.base.alpha_mode == AlphaMode::Blend
                    && water_quality > 0.05
                {
                    1.0
                } else {
                    0.0
                };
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

    let animations_inner = animations.bypass_change_detection();
    if animations_inner.entries.is_empty() {
        return;
    }

    scratch_ids.clear();
    let mut any_anim_mutated = false;
    for (&id, anim) in &mut animations_inner.entries {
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
            any_anim_mutated = true;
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
                any_anim_mutated = true;
                *texture = Some(handle.clone());
            }
        }
    }

    for dead_id in scratch_ids.drain(..) {
        if animations_inner.entries.remove(&dead_id).is_some() {
            any_anim_mutated = true;
        }
    }
    if any_anim_mutated {
        animations.set_changed();
    }
    // Capture `last_changed()` after all our own mutations (`settings` / `animations`).
    shared.last_materials_tick = Some(materials.last_changed());
}
