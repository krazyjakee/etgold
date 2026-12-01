//! CPU-side stage animation state (`animMap`, `videoMap`, `noise` waves) of materials.

use bevy::asset::AssetId;
use std::collections::HashMap;

use bevy::prelude::*;
use etgold_shader::{AlphaGen, MapSource, RgbGen, ShaderStage};

use super::*;
use crate::render::bsp_loader::{Q3DeformedSurface, Q3ModelDeform};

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
    /// mutate the material asset (#203).
    #[must_use]
    pub fn is_animated(&self) -> bool {
        self.has_cpu_wave() || self.has_anim_map() || self.video_map.is_some()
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

    /// Full-precision `f64` frame index at `time_sec` (drift-free over multi-hour matches, #376).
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
/// plus the `deformVertexes` state of shared model meshes (#283) evaluated by
/// [`crate::render::bsp_loader::update_q3_deforms_system`].
#[derive(Resource, Debug, Default)]
pub struct Q3MaterialAnimations {
    /// Animation state keyed by material asset.
    pub entries: HashMap<AssetId<Q3EnhancedMaterial>, Q3MaterialAnimation>,
    /// CPU deform state of `.md3` / `.mdc` model meshes, keyed by mesh asset (entries of
    /// dropped meshes are pruned by the deform system; kept across [`Self::clear`] because
    /// model meshes are cached across maps).
    pub model_deforms: HashMap<AssetId<Mesh>, Q3ModelDeform>,
}

impl Q3MaterialAnimations {
    /// Registers the deform state of a model surface mesh.
    pub fn register_model_deform(
        &mut self,
        mesh: &Handle<Mesh>,
        surface: Q3DeformedSurface,
    ) {
        self.model_deforms
            .insert(mesh.id(), Q3ModelDeform::new(surface));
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
