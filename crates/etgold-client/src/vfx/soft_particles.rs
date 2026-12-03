//! Visual Lab soft depth-blended particles (`#200`, `r_expSoftParticles`).
//!
//! When the feature is effective (Visual Lab on, not Classic, not opted out) the main camera gets
//! a [`SoftParticleDepthSource`]. Its render-world pass runs between the depth prepass and the
//! main pass and copies the camera's prepass depth (`DepthPrepass`, which the Visual Lab camera
//! system attaches for soft particles) into a filterable `R16Float` image, pre-scaled by
//! [`SOFT_DEPTH_SCALE`] so reverse-Z depth never drops into half-float subnormals. Smoke, fire
//! and explosion effects then use depth-soft `bevy_hanabi` variants (on every VFX quality) whose
//! [`SoftDepthFadeModifier`] reads that image and fades each billboard fragment by how far the
//! scene behind it is, so puffs never cut hard seams into walls and floors.
//!
//! Covert Ops smoke keeps its gameplay occlusion: the CPU sightline model ([`ActiveSmokePlume`]
//! radius / core opacity) is untouched, and its depth fade distance
//! ([`COVERT_SMOKE_SOFT_FADE_DISTANCE`]) stays short relative to the `160`-unit cloud radius so
//! billboards feather smoothly to `0` where they intersect walls and floors while the deep smoke
//! layers ahead of a player retain 100% of [`COVERT_SMOKE_CORE_OPACITY`].
//!
//! [`ActiveSmokePlume`]: crate::vfx::smoke::ActiveSmokePlume
//! [`COVERT_SMOKE_CORE_OPACITY`]: crate::vfx::smoke::COVERT_SMOKE_CORE_OPACITY

use bevy::asset::{RenderAssetUsages, uuid_handle};
use bevy::camera::CameraUpdateSystems;
use bevy::core_pipeline::schedule::{Core3d, Core3dSystems};
use bevy::prelude::*;
use bevy::render::extract_component::{ExtractComponent, ExtractComponentPlugin};
use bevy::render::render_resource::{SpecializedRenderPipelines, TextureFormat};
use bevy::render::{GpuResourceAppExt, Render, RenderApp, RenderStartup, RenderSystems};
use bevy_hanabi::{EffectMaterial, EffectSystems, Module, ParticleEffect, SlotDimension};

use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::presets::RenderSettings;
use crate::render::sky::SkyPortalCamera;
use crate::render::visual_lab::VisualLabConfig;
use crate::vfx::HanabiTextureBindGeneration;
use crate::vfx::particles::VfxEffectPresets;

mod depth_copy;
mod modifiers;
#[cfg(test)]
mod tests;

use depth_copy::{
    SoftDepthCopyPipeline, init_soft_depth_copy_pipeline, prepare_soft_depth_copy_pipelines,
    soft_depth_copy_pass,
};
pub use modifiers::{AlphaDiscardModifier, SoftDepthFadeModifier, SoftPuffModifier};
#[cfg(test)]
pub use modifiers::{soft_depth_fade, soft_puff_alpha};

/// Name of the scene-depth texture slot of depth-soft effects.
pub const SOFT_DEPTH_SLOT: &str = "etgold_scene_depth";

/// Reverse-Z depth is stored multiplied by this so far depths stay normal half floats.
pub const SOFT_DEPTH_SCALE: f32 = 16384.0;

/// Fade distance (Quake units) of fire / explosion / burning-tank smoke billboards.
pub const SOFT_PARTICLE_FADE_DISTANCE: f32 = 24.0;

/// Fade distance (Quake units) of Covert Ops smoke puffs (short: only the wall/floor contact seam,
/// well below half the puff spacing so the cloud core keeps 100% of its stock opacity).
pub const COVERT_SMOKE_SOFT_FADE_DISTANCE: f32 = 24.0;

/// Minimum fraction of a Covert Ops smoke puff's opacity at exact geometry contact (`0.0` so
/// billboards feather smoothly into walls and floors instead of cutting hard seams).
pub const COVERT_SMOKE_SOFT_MIN_FADE: f32 = 0.0;

/// Stable handle of the embedded depth-copy shader.
pub const SOFT_PARTICLE_DEPTH_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001200");

/// Embedded depth-copy shader source (WESL).
pub const SOFT_PARTICLE_DEPTH_SHADER_SOURCE: &str =
    include_str!("../../assets/shaders/soft_particle_depth.wgsl");

/// Depth-soft parameters for an effect builder.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SoftDepthParams {
    /// Fade distance in world units.
    pub fade_distance: f32,
    /// Minimum kept opacity fraction.
    pub min_fade: f32,
}

impl SoftDepthParams {
    /// Fire / explosion / burning-tank smoke.
    pub const FIRE: Self = Self {
        fade_distance: SOFT_PARTICLE_FADE_DISTANCE,
        min_fade: 0.0,
    };
    /// Covert Ops smoke (gameplay occlusion preserved).
    pub const COVERT_SMOKE: Self = Self {
        fade_distance: COVERT_SMOKE_SOFT_FADE_DISTANCE,
        min_fade: COVERT_SMOKE_SOFT_MIN_FADE,
    };

    /// Adds the scene-depth slot to `module` and returns the matching render modifier.
    pub fn attach(self, module: &mut Module, additive: bool) -> SoftDepthFadeModifier {
        module.add_texture_slot(SOFT_DEPTH_SLOT, SlotDimension::D2);
        let slot = module
            .texture_layout()
            .get_slot_by_name(SOFT_DEPTH_SLOT)
            .unwrap_or(0) as u32;
        SoftDepthFadeModifier {
            slot,
            fade_distance: self.fade_distance,
            min_fade: self.min_fade,
            additive,
        }
    }
}

/// Main-world scene-depth copy target for depth-soft particles.
#[derive(Resource, Debug, Clone, Default)]
pub struct SoftParticleDepth {
    /// Current `R16Float` depth copy (sized to the main camera), `None` while the feature is off.
    pub image: Option<Handle<Image>>,
    /// Size of [`Self::image`].
    pub size: UVec2,
}

impl SoftParticleDepth {
    /// [`EffectMaterial`] binding the depth copy, when the feature is active.
    #[must_use]
    pub fn material(&self) -> Option<EffectMaterial> {
        self.image.as_ref().map(|image| EffectMaterial {
            images: vec![image.clone()],
        })
    }
}

/// Marker of effect entities spawned with a depth-soft variant (their [`EffectMaterial`] follows
/// [`SoftParticleDepth::image`]).
#[derive(Component, Debug, Clone, Copy)]
pub struct SoftDepthParticle;

/// Camera component: copy this view's prepass depth into `image` (render world).
#[derive(Component, Clone, Debug, PartialEq, ExtractComponent)]
#[extract_component_filter(With<Camera>)]
#[extract_app(RenderApp)]
pub struct SoftParticleDepthSource {
    /// Destination `R16Float` image.
    pub image: Handle<Image>,
    /// Whether at least one [`SoftDepthParticle`] emitter is currently active/visible (#371).
    pub has_active_emitters: bool,
}

/// Creates the `R16Float` depth-copy target of `size` (GPU-only, zero = "infinitely far").
#[must_use]
pub fn new_soft_depth_image(size: UVec2) -> Image {
    let mut image =
        Image::new_target_texture(size.x.max(1), size.y.max(1), TextureFormat::R16Float, None);
    image.asset_usage = RenderAssetUsages::RENDER_WORLD;
    image
}

/// Keeps [`SoftParticleDepth`], the main camera's [`SoftParticleDepthSource`] and live soft
/// effects' [`EffectMaterial`]s in sync with `r_expSoftParticles` and the camera size (`#200`).
///
/// Allocation is deferred until `cam.physical_target_size()` reports a real non-zero viewport so
/// no temporary `1x1` depth texture is ever published and dropped on frame 1 (`#352`). Once
/// allocated, that single `Handle<Image>` is reused across off/on toggles and resizes because
/// `bevy_hanabi 0.20` caches its `@group(2)` material bind group without hashing image asset IDs.
/// The depth-copy and fragment shaders both map via normalized UV so the reused target stays
/// full-frame even after a resize.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn sync_soft_particle_depth_system(
    mut commands: Commands,
    config: Option<Res<VisualLabConfig>>,
    settings: Option<Res<RenderSettings>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    mut depth: ResMut<SoftParticleDepth>,
    mut images: ResMut<Assets<Image>>,
    mut bind_gen: Option<ResMut<HanabiTextureBindGeneration>>,
    cameras: Query<
        (Entity, &Camera, Option<&SoftParticleDepthSource>),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut soft_effects: Query<(&mut EffectMaterial, Option<&Visibility>), With<SoftDepthParticle>>,
    sorted_smoke: Option<Res<crate::vfx::sorted_smoke::SortedSmokePool>>,
    mut cached: Local<Option<(Handle<Image>, UVec2)>>,
) {
    let preset = settings
        .as_deref()
        .map_or(crate::render::presets::VisualPreset::EtGold, |s| s.preset);
    let map_name = loaded_map.as_deref().and_then(|m| m.map_name.as_deref());
    let enabled = config
        .as_deref()
        .is_some_and(|c| c.effective(preset, map_name).soft_particles);
    let main = cameras.iter().next();

    let wanted_size = main
        .filter(|_| enabled)
        .and_then(|(_, cam, _)| cam.physical_target_size().filter(|s| s.x > 0 && s.y > 0));
    match wanted_size {
        Some(size) => {
            let (handle, active_size) = match cached.as_ref().cloned() {
                Some(pair) => pair,
                None => {
                    let handle = images.add(new_soft_depth_image(size));
                    *cached = Some((handle.clone(), size));
                    if let Some(bind_gen) = bind_gen.as_deref_mut() {
                        bind_gen.bump();
                    }
                    (handle, size)
                }
            };
            if depth.image.as_ref() != Some(&handle) || depth.size != active_size {
                depth.image = Some(handle);
                depth.size = active_size;
            }
        }
        None if depth.image.is_some() => {
            depth.image = None;
            depth.size = UVec2::ZERO;
        }
        None => {}
    }

    // Track whether at least one soft-depth emitter (Hanabi or depth-sorted smoke) is
    // active/visible so `soft_depth_copy_pass` can skip the fullscreen `R16Float` copy pass
    // completely when no soft particles are active (#371), while keeping live soft effects
    // synchronized on slot 0.
    let mut has_active_emitters = sorted_smoke.as_deref().is_some_and(|pool| !pool.is_empty());
    let active_depth_image = depth.image.as_ref();
    for (mut material, vis) in &mut soft_effects {
        if vis.is_none_or(|v| *v != Visibility::Hidden) {
            has_active_emitters = true;
        }
        if let Some(image) = active_depth_image
            && material.images.first() != Some(image)
        {
            if material.images.is_empty() {
                material.images.push(image.clone());
            } else {
                material.images[0] = image.clone();
            }
        }
    }

    for (entity, _, source) in &cameras {
        let is_main = main.is_some_and(|(e, _, _)| e == entity);
        match (depth.image.as_ref().filter(|_| is_main), source) {
            (Some(image), Some(src))
                if src.image == *image && src.has_active_emitters == has_active_emitters => {}
            (Some(image), _) => {
                commands.entity(entity).insert(SoftParticleDepthSource {
                    image: image.clone(),
                    has_active_emitters,
                });
            }
            (None, Some(_)) => {
                commands.entity(entity).remove::<SoftParticleDepthSource>();
            }
            (None, None) => {}
        }
    }
}

/// Atomically upgrades newly spawned smoke/fire/explosion effects (including continuous entity
/// plumes such as Covert Ops smoke grenades and burning wrecks from `entity_fx`) to their
/// scene-depth soft variants before `bevy_hanabi` compiles them (`#200`).
#[allow(clippy::type_complexity)]
pub fn attach_soft_depth_to_new_effects_system(
    mut commands: Commands,
    depth: Res<SoftParticleDepth>,
    presets: Option<Res<VfxEffectPresets>>,
    new_effects: Query<
        (Entity, &ParticleEffect, Option<&EffectMaterial>),
        (Added<ParticleEffect>, Without<SoftDepthParticle>),
    >,
    mut depth_sources: Query<&mut SoftParticleDepthSource>,
) {
    let (Some(depth_img), Some(presets)) = (depth.image.as_ref(), presets.as_deref()) else {
        return;
    };
    let mut upgraded_any = false;
    for (entity, pe, existing_mat) in &new_effects {
        if let Some(soft_handle) = presets.soft_depth_variant_for(&pe.handle) {
            let mut images = Vec::with_capacity(1 + existing_mat.map_or(0, |m| m.images.len()));
            images.push(depth_img.clone());
            if let Some(existing) = existing_mat {
                images.extend(existing.images.iter().cloned());
            }
            let mut upgraded = ParticleEffect::new(soft_handle);
            upgraded.prng_seed = pe.prng_seed;
            commands.entity(entity).insert((
                upgraded,
                EffectMaterial { images },
                SoftDepthParticle,
            ));
            upgraded_any = true;
        }
    }
    if upgraded_any {
        for mut src in &mut depth_sources {
            if !src.has_active_emitters {
                src.has_active_emitters = true;
            }
        }
    }
}

/// Registers the soft-particle scene-depth copy (`#200`).
#[derive(Debug, Default, Clone, Copy)]
pub struct SoftParticleDepthPlugin;

/// Register the embedded `soft_particle_depth.wgsl` shader under
/// [`SOFT_PARTICLE_DEPTH_SHADER_HANDLE`].
pub(crate) fn register_soft_particle_depth_shader(app: &mut App) {
    crate::render::shader_reload::register_embedded_shader(
        app,
        &SOFT_PARTICLE_DEPTH_SHADER_HANDLE,
        "soft_particle_depth.wgsl",
        "embedded://etgold_client/soft_particle_depth.wesl",
        crate::render::shader_reload::ShaderKind::Wesl,
        SOFT_PARTICLE_DEPTH_SHADER_SOURCE,
    );
}

impl Plugin for SoftParticleDepthPlugin {
    fn build(&self, app: &mut App) {
        register_soft_particle_depth_shader(app);
        app.init_resource::<SoftParticleDepth>()
            .add_plugins(ExtractComponentPlugin::<SoftParticleDepthSource>::default())
            .add_systems(
                PostUpdate,
                (
                    sync_soft_particle_depth_system.after(CameraUpdateSystems),
                    attach_soft_depth_to_new_effects_system
                        .after(sync_soft_particle_depth_system)
                        .before(EffectSystems::CompileEffects),
                ),
            );

        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app
            .init_gpu_resource::<SpecializedRenderPipelines<SoftDepthCopyPipeline>>()
            .add_systems(RenderStartup, init_soft_depth_copy_pipeline)
            .add_systems(
                Render,
                prepare_soft_depth_copy_pipelines.in_set(RenderSystems::Prepare),
            )
            .add_systems(
                Core3d,
                soft_depth_copy_pass
                    .after(Core3dSystems::Prepass)
                    .before(Core3dSystems::MainPass),
            );
    }
}
