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

use std::borrow::Cow;

use bevy::asset::{RenderAssetUsages, uuid_handle};
use bevy::camera::CameraUpdateSystems;
use bevy::core_pipeline::FullscreenShader;
use bevy::core_pipeline::prepass::ViewPrepassTextures;
use bevy::core_pipeline::schedule::{Core3d, Core3dSystems};
use bevy::prelude::*;
use bevy::render::extract_component::{ExtractComponent, ExtractComponentPlugin};
use bevy::render::render_asset::RenderAssets;
use bevy::render::render_resource::binding_types::{
    texture_depth_2d, texture_depth_2d_multisampled,
};
use bevy::render::render_resource::{
    BindGroupEntries, BindGroupLayoutDescriptor, BindGroupLayoutEntries, CachedRenderPipelineId,
    ColorTargetState, ColorWrites, FragmentState, Operations, PipelineCache,
    RenderPassColorAttachment, RenderPassDescriptor, RenderPipelineDescriptor, ShaderStages,
    SpecializedRenderPipeline, SpecializedRenderPipelines, TextureFormat,
};
use bevy::render::renderer::{RenderContext, ViewQuery};
use bevy::render::texture::GpuImage;
use bevy::render::view::ExtractedView;
use bevy::render::{GpuResourceAppExt, Render, RenderApp, RenderStartup, RenderSystems};
use bevy_hanabi::{
    Attribute, EffectMaterial, EffectSystems, EvalContext, ExprError, Modifier, ModifierContext,
    Module, ParticleEffect, RenderContext as HanabiRenderContext, RenderModifier, ShaderWriter,
    SlotDimension,
};

use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::presets::RenderSettings;
use crate::render::sky::SkyPortalCamera;
use crate::render::visual_lab::VisualLabConfig;
use crate::vfx::HanabiTextureBindGeneration;
use crate::vfx::particles::VfxEffectPresets;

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

/// CPU mirror of the fragment fade: `scene_minus_particle` = distance from the billboard
/// fragment to the scene surface behind it (Quake units).
#[must_use]
pub fn soft_depth_fade(scene_minus_particle: f32, fade_distance: f32, min_fade: f32) -> f32 {
    let x = (scene_minus_particle / fade_distance.max(1e-3)).clamp(0.0, 1.0);
    let s = x * x * (3.0 - 2.0 * x);
    min_fade + (1.0 - min_fade) * s
}

/// `bevy_hanabi` render modifier fading billboard fragments against the scene depth copy.
#[derive(Debug, Clone, Copy, PartialEq, Reflect)]
pub struct SoftDepthFadeModifier {
    /// Index of the [`SOFT_DEPTH_SLOT`] texture slot in the effect module.
    pub slot: u32,
    /// Fade distance in world units.
    pub fade_distance: f32,
    /// Minimum kept opacity fraction (`0` = full fade at contact).
    pub min_fade: f32,
    /// Additive effects fade their colour instead of their alpha.
    pub additive: bool,
}

impl SoftDepthFadeModifier {
    /// WGSL fragment code of the modifier.
    #[must_use]
    pub fn fragment_code(&self) -> String {
        let slot = self.slot;
        let fade = self.fade_distance.max(1e-3);
        let min_fade = self.min_fade.clamp(0.0, 1.0);
        let apply = if self.additive {
            "color = vec4<f32>(color.rgb * sd_fade, color.a * sd_fade);"
        } else {
            "color.a = color.a * sd_fade;"
        };
        format!(
            "    // SoftDepthFadeModifier (etgold #200)
    {{
        let sd_dims = vec2<i32>(textureDimensions(material_texture_{slot}));
        let sd_uv = clamp(
            (in.position.xy - view.viewport.xy) / max(view.viewport.zw, vec2<f32>(1.0)),
            vec2<f32>(0.0),
            vec2<f32>(1.0),
        );
        let sd_coord = clamp(
            vec2<i32>(sd_uv * vec2<f32>(sd_dims)),
            vec2<i32>(0),
            max(sd_dims - vec2<i32>(1), vec2<i32>(0)),
        );
        let sd_scene = textureLoad(material_texture_{slot}, sd_coord, 0).r / {SOFT_DEPTH_SCALE:.1};
        let sd_near = view.clip_from_view[3][2];
        let sd_particle_z = sd_near / max(in.position.z, 1e-9);
        let sd_scene_z = sd_near / max(sd_scene, 1e-9);
        let sd_x = clamp((sd_scene_z - sd_particle_z) / {fade:.4}, 0.0, 1.0);
        let sd_fade = mix({min_fade:.4}, 1.0, sd_x * sd_x * (3.0 - 2.0 * sd_x));
        {apply}
        if (color.a < 0.004) {{
            discard;
        }}
    }}
"
        )
    }
}

impl Modifier for SoftDepthFadeModifier {
    fn context(&self) -> ModifierContext {
        ModifierContext::Render
    }

    fn as_render(&self) -> Option<&dyn RenderModifier> {
        Some(self)
    }

    fn as_render_mut(&mut self) -> Option<&mut dyn RenderModifier> {
        Some(self)
    }

    fn into_boxed_render(self: Box<Self>) -> Option<Box<dyn RenderModifier>> {
        Some(self)
    }

    fn attributes(&self) -> Cow<'_, [Attribute]> {
        Cow::Borrowed(&[])
    }

    fn boxed_clone(&self) -> Box<dyn Modifier> {
        Box::new(*self)
    }

    fn apply(&self, _module: &mut Module, context: &mut ShaderWriter) -> Result<(), ExprError> {
        Err(ExprError::InvalidModifierContext(
            context.modifier_context(),
            ModifierContext::Render,
            "",
        ))
    }
}

impl RenderModifier for SoftDepthFadeModifier {
    fn apply_render(
        &self,
        _module: &mut Module,
        context: &mut HanabiRenderContext,
    ) -> Result<(), ExprError> {
        context.fragment_code += &self.fragment_code();
        Ok(())
    }

    fn boxed_render_clone(&self) -> Box<dyn RenderModifier> {
        Box::new(*self)
    }

    fn as_modifier(&self) -> &dyn Modifier {
        self
    }
}

/// CPU mirror of [`SoftPuffModifier`]: opacity factor of a puff billboard at normalized radius
/// `d` (`0` = centre, `1` = edge), solid inside `inner` and smoothly falling to `0` at the edge.
#[must_use]
pub fn soft_puff_alpha(d: f32, inner: f32) -> f32 {
    let inner = inner.clamp(0.0, 0.99);
    let x = ((d - inner) / (1.0 - inner)).clamp(0.0, 1.0);
    1.0 - x * x * (3.0 - 2.0 * x)
}

/// `bevy_hanabi` render modifier giving round smoke / dust billboards a soft radial falloff
/// (ET's blurry `smokePuff` sprite) instead of [`RoundModifier`]'s hard-edged discard disc,
/// which stacks into flat, cut-out circles.
///
/// [`RoundModifier`]: bevy_hanabi::RoundModifier
#[derive(Debug, Clone, Copy, PartialEq, Reflect)]
pub struct SoftPuffModifier {
    /// Normalized radius inside which the puff keeps full opacity.
    pub inner: f32,
    /// Additive effects fade their colour instead of their alpha.
    pub additive: bool,
}

impl SoftPuffModifier {
    /// Soft smoke puff (most of the sprite feathers out).
    pub const SOFT: Self = Self {
        inner: 0.3,
        additive: false,
    };
    /// Firmer puff for the Classic preset (fewer, larger sprites keep the same coverage).
    pub const FIRM: Self = Self {
        inner: 0.5,
        additive: false,
    };

    /// WGSL fragment code of the modifier.
    #[must_use]
    pub fn fragment_code(&self) -> String {
        let inner = self.inner.clamp(0.0, 0.99);
        let apply = if self.additive {
            "color = vec4<f32>(color.rgb * sp_fade, color.a * sp_fade);"
        } else {
            "color.a = color.a * sp_fade;"
        };
        format!(
            "    // SoftPuffModifier (etgold #268)
    {{
        let sp_d = length(in.uv * 2.0 - vec2<f32>(1.0));
        if (sp_d >= 1.0) {{
            discard;
        }}
        let sp_x = clamp((sp_d - {inner:.4}) / {span:.4}, 0.0, 1.0);
        let sp_fade = 1.0 - sp_x * sp_x * (3.0 - 2.0 * sp_x);
        {apply}
        if (color.a < 0.004) {{
            discard;
        }}
    }}
",
            span = 1.0 - inner,
        )
    }
}

impl Modifier for SoftPuffModifier {
    fn context(&self) -> ModifierContext {
        ModifierContext::Render
    }

    fn as_render(&self) -> Option<&dyn RenderModifier> {
        Some(self)
    }

    fn as_render_mut(&mut self) -> Option<&mut dyn RenderModifier> {
        Some(self)
    }

    fn into_boxed_render(self: Box<Self>) -> Option<Box<dyn RenderModifier>> {
        Some(self)
    }

    fn attributes(&self) -> Cow<'_, [Attribute]> {
        Cow::Borrowed(&[])
    }

    fn boxed_clone(&self) -> Box<dyn Modifier> {
        Box::new(*self)
    }

    fn apply(&self, _module: &mut Module, context: &mut ShaderWriter) -> Result<(), ExprError> {
        Err(ExprError::InvalidModifierContext(
            context.modifier_context(),
            ModifierContext::Render,
            "",
        ))
    }
}

impl RenderModifier for SoftPuffModifier {
    fn apply_render(
        &self,
        _module: &mut Module,
        context: &mut HanabiRenderContext,
    ) -> Result<(), ExprError> {
        context.set_needs_uv();
        context.fragment_code += &self.fragment_code();
        Ok(())
    }

    fn boxed_render_clone(&self) -> Box<dyn RenderModifier> {
        Box::new(*self)
    }

    fn as_modifier(&self) -> &dyn Modifier {
        self
    }
}

/// `bevy_hanabi` render modifier discarding transparent sprite fragments (`color.a < 0.004`)
/// after sprite texture modulation to cut overdraw on large smoke and explosion billboards (#371).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Reflect)]
pub struct AlphaDiscardModifier;

impl AlphaDiscardModifier {
    /// WGSL fragment code discarding near-zero alpha fragments.
    #[must_use]
    pub fn fragment_code() -> &'static str {
        "    // AlphaDiscardModifier (etgold #371)
    if (color.a < 0.004) {
        discard;
    }
"
    }
}

impl Modifier for AlphaDiscardModifier {
    fn context(&self) -> ModifierContext {
        ModifierContext::Render
    }

    fn as_render(&self) -> Option<&dyn RenderModifier> {
        Some(self)
    }

    fn as_render_mut(&mut self) -> Option<&mut dyn RenderModifier> {
        Some(self)
    }

    fn into_boxed_render(self: Box<Self>) -> Option<Box<dyn RenderModifier>> {
        Some(self)
    }

    fn attributes(&self) -> Cow<'_, [Attribute]> {
        Cow::Borrowed(&[])
    }

    fn boxed_clone(&self) -> Box<dyn Modifier> {
        Box::new(*self)
    }

    fn apply(&self, _module: &mut Module, context: &mut ShaderWriter) -> Result<(), ExprError> {
        Err(ExprError::InvalidModifierContext(
            context.modifier_context(),
            ModifierContext::Render,
            "",
        ))
    }
}

impl RenderModifier for AlphaDiscardModifier {
    fn apply_render(
        &self,
        _module: &mut Module,
        context: &mut HanabiRenderContext,
    ) -> Result<(), ExprError> {
        context.fragment_code += Self::fragment_code();
        Ok(())
    }

    fn boxed_render_clone(&self) -> Box<dyn RenderModifier> {
        Box::new(*self)
    }

    fn as_modifier(&self) -> &dyn Modifier {
        self
    }
}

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
    mut cached: Local<Option<(Handle<Image>, UVec2)>>,
) {
    let preset = settings
        .as_deref()
        .map_or(crate::render::presets::VisualPreset::Enhanced, |s| s.preset);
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

    // Track whether at least one soft-depth emitter is active/visible so `soft_depth_copy_pass`
    // can skip the fullscreen `R16Float` copy pass completely when no soft particles are active
    // (#371), while keeping live soft effects synchronized on slot 0.
    let mut has_active_emitters = false;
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
            commands.entity(entity).insert((
                ParticleEffect::new(soft_handle),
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

impl Plugin for SoftParticleDepthPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut shaders) = app.world_mut().get_resource_mut::<Assets<Shader>>() {
            let shader = Shader::from_wesl(
                SOFT_PARTICLE_DEPTH_SHADER_SOURCE,
                "embedded://etgold_client/soft_particle_depth.wesl",
            );
            let _ = shaders.insert(&SOFT_PARTICLE_DEPTH_SHADER_HANDLE, shader);
        }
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

/// Render-world depth-copy pipeline resources.
#[derive(Resource)]
pub struct SoftDepthCopyPipeline {
    layout_single: BindGroupLayoutDescriptor,
    layout_multisampled: BindGroupLayoutDescriptor,
    fullscreen_shader: FullscreenShader,
}

fn init_soft_depth_copy_pipeline(mut commands: Commands, fullscreen_shader: Res<FullscreenShader>) {
    commands.insert_resource(SoftDepthCopyPipeline {
        layout_single: BindGroupLayoutDescriptor::new(
            "etgold_soft_depth_copy_layout",
            &BindGroupLayoutEntries::single(ShaderStages::FRAGMENT, texture_depth_2d()),
        ),
        layout_multisampled: BindGroupLayoutDescriptor::new(
            "etgold_soft_depth_copy_layout_ms",
            &BindGroupLayoutEntries::single(
                ShaderStages::FRAGMENT,
                texture_depth_2d_multisampled(),
            ),
        ),
        fullscreen_shader: fullscreen_shader.clone(),
    });
}

impl SpecializedRenderPipeline for SoftDepthCopyPipeline {
    /// `true` = multisampled prepass depth.
    type Key = bool;

    fn specialize(&self, multisampled: Self::Key) -> RenderPipelineDescriptor {
        RenderPipelineDescriptor {
            label: Some("etgold_soft_depth_copy".into()),
            layout: vec![if multisampled {
                self.layout_multisampled.clone()
            } else {
                self.layout_single.clone()
            }],
            vertex: self.fullscreen_shader.to_vertex_state(),
            fragment: Some(FragmentState {
                shader: SOFT_PARTICLE_DEPTH_SHADER_HANDLE,
                shader_defs: if multisampled {
                    vec!["MULTISAMPLED".into()]
                } else {
                    Vec::new()
                },
                targets: vec![Some(ColorTargetState {
                    format: TextureFormat::R16Float,
                    blend: None,
                    write_mask: ColorWrites::ALL,
                })],
                ..default()
            }),
            ..default()
        }
    }
}

/// Per-view specialized depth-copy pipeline (`bool` = multisampled).
#[derive(Component)]
pub struct ViewSoftDepthCopyPipeline(CachedRenderPipelineId, bool);

fn prepare_soft_depth_copy_pipelines(
    mut commands: Commands,
    pipeline_cache: Res<PipelineCache>,
    mut pipelines: ResMut<SpecializedRenderPipelines<SoftDepthCopyPipeline>>,
    pipeline: Res<SoftDepthCopyPipeline>,
    views: Query<(Entity, &Msaa), (With<ExtractedView>, With<SoftParticleDepthSource>)>,
) {
    for (entity, msaa) in &views {
        let multisampled = msaa.samples() > 1;
        let id = pipelines.specialize(&pipeline_cache, &pipeline, multisampled);
        commands
            .entity(entity)
            .insert(ViewSoftDepthCopyPipeline(id, multisampled));
    }
}

fn soft_depth_copy_pass(
    view: ViewQuery<(
        &ViewPrepassTextures,
        &SoftParticleDepthSource,
        &ViewSoftDepthCopyPipeline,
    )>,
    copy_pipeline: Res<SoftDepthCopyPipeline>,
    pipeline_cache: Res<PipelineCache>,
    gpu_images: Res<RenderAssets<GpuImage>>,
    mut cached_bg: Local<
        Option<(
            bevy::render::render_resource::TextureViewId,
            bool,
            bevy::render::render_resource::BindGroup,
        )>,
    >,
    mut ctx: RenderContext,
) {
    let (prepass, source, view_pipeline) = view.into_inner();
    if !source.has_active_emitters {
        return;
    }
    let Some(depth_view) = prepass.depth_only_view() else {
        return;
    };
    let Some(target) = gpu_images.get(&source.image) else {
        return;
    };
    // Guard against zero-sized targets; UV mapping handles mismatched sizes across resizes.
    let size = target.texture_descriptor.size;
    if size.width == 0 || size.height == 0 || prepass.size.width == 0 || prepass.size.height == 0 {
        return;
    }
    let Some(pipeline) = pipeline_cache.get_render_pipeline(view_pipeline.0) else {
        return;
    };
    let layout = if view_pipeline.1 {
        &copy_pipeline.layout_multisampled
    } else {
        &copy_pipeline.layout_single
    };
    let depth_id = depth_view.id();
    let bind_group = match cached_bg.as_ref() {
        Some((id, msaa, bg)) if *id == depth_id && *msaa == view_pipeline.1 => bg,
        _ => {
            let bg = ctx.render_device().create_bind_group(
                "etgold_soft_depth_copy_bind_group",
                &pipeline_cache.get_bind_group_layout(layout),
                &BindGroupEntries::single(depth_view),
            );
            &cached_bg.insert((depth_id, view_pipeline.1, bg)).2
        }
    };
    let pass_descriptor = RenderPassDescriptor {
        label: Some("etgold_soft_depth_copy"),
        color_attachments: &[Some(RenderPassColorAttachment {
            view: &target.texture_view,
            depth_slice: None,
            resolve_target: None,
            ops: Operations::default(),
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    };
    let mut pass = ctx.command_encoder().begin_render_pass(&pass_descriptor);
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, bind_group, &[]);
    pass.draw(0..3, 0..1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fade_curve_is_monotonic_and_respects_the_floor() {
        assert_eq!(soft_depth_fade(0.0, 24.0, 0.0), 0.0);
        assert_eq!(soft_depth_fade(-50.0, 24.0, 0.0), 0.0);
        assert_eq!(soft_depth_fade(24.0, 24.0, 0.0), 1.0);
        assert_eq!(soft_depth_fade(1000.0, 24.0, 0.0), 1.0);
        let mut prev = 0.0;
        for i in 0..=48 {
            let f = soft_depth_fade(i as f32 * 0.5, 24.0, 0.0);
            assert!(f >= prev);
            prev = f;
        }
        assert_eq!(
            soft_depth_fade(
                0.0,
                COVERT_SMOKE_SOFT_FADE_DISTANCE,
                COVERT_SMOKE_SOFT_MIN_FADE
            ),
            COVERT_SMOKE_SOFT_MIN_FADE
        );
    }

    #[test]
    fn fragment_code_reads_the_slot_and_floors_the_fade() {
        let code = SoftDepthFadeModifier {
            slot: 0,
            fade_distance: 12.0,
            min_fade: 0.6,
            additive: false,
        }
        .fragment_code();
        assert!(code.contains("textureLoad(material_texture_0"));
        assert!(code.contains("mix(0.6000, 1.0"));
        assert!(code.contains("color.a = color.a * sd_fade"));
        let add = SoftDepthFadeModifier {
            slot: 1,
            fade_distance: 24.0,
            min_fade: 0.0,
            additive: true,
        }
        .fragment_code();
        assert!(add.contains("material_texture_1"));
        assert!(add.contains("color.rgb * sd_fade"));
    }

    #[test]
    fn soft_puff_feathers_to_the_edge_instead_of_a_hard_disc() {
        // Solid core, smooth monotonic falloff, fully transparent at the rim.
        assert_eq!(soft_puff_alpha(0.0, 0.3), 1.0);
        assert_eq!(soft_puff_alpha(0.3, 0.3), 1.0);
        assert_eq!(soft_puff_alpha(1.0, 0.3), 0.0);
        let mid = soft_puff_alpha(0.65, 0.3);
        assert!(mid > 0.1 && mid < 0.9, "half-way is translucent: {mid}");
        let mut prev = 1.0;
        for i in 0..=20 {
            let a = soft_puff_alpha(i as f32 / 20.0, 0.3);
            assert!(a <= prev);
            prev = a;
        }
        // Classic keeps a firmer core.
        assert!(soft_puff_alpha(0.65, 0.5) > mid);

        let code = SoftPuffModifier::SOFT.fragment_code();
        assert!(code.contains("in.uv"));
        assert!(code.contains("color.a = color.a * sp_fade"));
        assert!(code.contains("(sp_d - 0.3000) / 0.7000"));
        let add = SoftPuffModifier {
            inner: 0.3,
            additive: true,
        }
        .fragment_code();
        assert!(add.contains("color.rgb * sp_fade"));
    }

    fn camera_with_target_size(size: UVec2) -> (Camera3d, Camera) {
        let mut cam = Camera::default();
        cam.computed.target_info = Some(bevy::camera::RenderTargetInfo {
            physical_size: size,
            scale_factor: 1.0,
        });
        (Camera3d::default(), cam)
    }

    #[test]
    fn depth_target_follows_toggle_and_camera() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<Image>()
            .insert_resource(RenderSettings::default())
            .init_resource::<LoadedMapAssets>()
            .init_resource::<VisualLabConfig>()
            .add_plugins(SoftParticleDepthPlugin);
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        app.update();
        assert!(app.world().resource::<SoftParticleDepth>().image.is_none());
        assert!(app.world().get::<SoftParticleDepthSource>(cam).is_none());

        {
            let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
            cfg.enabled = true;
            cfg.soft_particles = true;
        }
        // Frame 1 before the camera has a real physical target size must NOT allocate a 1x1 image.
        app.update();
        assert!(app.world().resource::<SoftParticleDepth>().image.is_none());
        assert!(app.world().get::<SoftParticleDepthSource>(cam).is_none());

        // Once the camera reports a real viewport size, allocate the persistent target.
        app.world_mut()
            .get_mut::<Camera>(cam)
            .unwrap()
            .computed
            .target_info = Some(bevy::camera::RenderTargetInfo {
            physical_size: UVec2::new(640, 480),
            scale_factor: 1.0,
        });
        app.update();
        let image = app
            .world()
            .resource::<SoftParticleDepth>()
            .image
            .clone()
            .expect("depth target");
        let src = app.world().get::<SoftParticleDepthSource>(cam).unwrap();
        assert_eq!(src.image, image);
        assert!(
            !src.has_active_emitters,
            "depth copy pass stays idle while no soft particle emitters exist"
        );
        let img = app.world().resource::<Assets<Image>>().get(&image).unwrap();
        assert_eq!(img.texture_descriptor.format, TextureFormat::R16Float);
        assert_eq!(img.texture_descriptor.size.width, 640);
        assert_eq!(img.texture_descriptor.size.height, 480);

        // A soft effect entity follows the target and activates the depth copy pass.
        let fx = app
            .world_mut()
            .spawn((
                SoftDepthParticle,
                Visibility::Inherited,
                EffectMaterial {
                    images: vec![Handle::default()],
                },
            ))
            .id();
        app.update();
        assert_eq!(
            app.world().get::<EffectMaterial>(fx).unwrap().images,
            vec![image.clone()]
        );
        assert!(
            app.world()
                .get::<SoftParticleDepthSource>(cam)
                .unwrap()
                .has_active_emitters
        );
        // Hiding the only soft emitter deactivates the depth copy pass again.
        *app.world_mut().get_mut::<Visibility>(fx).unwrap() = Visibility::Hidden;
        app.update();
        assert!(
            !app.world()
                .get::<SoftParticleDepthSource>(cam)
                .unwrap()
                .has_active_emitters
        );
        // Steady state: no new image each frame.
        app.update();
        assert_eq!(
            app.world().resource::<SoftParticleDepth>().image.as_ref(),
            Some(&image)
        );

        // Classic (or the cvar off) drops the target and the camera source.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(crate::render::presets::VisualPreset::Classic);
        app.update();
        assert!(app.world().resource::<SoftParticleDepth>().image.is_none());
        assert!(app.world().get::<SoftParticleDepthSource>(cam).is_none());

        // Re-enabling reuses the cached image handle so Hanabi's material bind groups never
        // dangle on a dropped texture after off/on toggles.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(crate::render::presets::VisualPreset::Enhanced);
        app.update();
        assert_eq!(
            app.world().resource::<SoftParticleDepth>().image.as_ref(),
            Some(&image)
        );
    }

    #[test]
    fn newly_spawned_hard_smoke_and_fire_upgrade_to_soft_depth_before_compile() {
        use crate::vfx::particles::{VfxEffectPresets, init_vfx_presets};
        use bevy_hanabi::EffectAsset;

        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<Image>()
            .init_resource::<Assets<EffectAsset>>()
            .init_resource::<Assets<Mesh>>()
            .init_resource::<Assets<StandardMaterial>>()
            .insert_resource(RenderSettings::default())
            .init_resource::<LoadedMapAssets>()
            .insert_resource(VisualLabConfig {
                enabled: true,
                soft_particles: true,
                ..Default::default()
            })
            .add_plugins(SoftParticleDepthPlugin)
            .add_systems(Startup, init_vfx_presets);
        app.world_mut()
            .spawn(camera_with_target_size(UVec2::new(640, 480)));
        app.update();

        let (covert_hard, covert_soft, fire_hard, fire_soft) = {
            let p = app.world().resource::<VfxEffectPresets>();
            (
                p.smoke_covert_enhanced.clone(),
                p.smoke_covert_enhanced_soft_depth.clone(),
                p.fx.fire.clone(),
                p.fx.fire_soft_depth.clone(),
            )
        };
        let smoke_ent = app.world_mut().spawn(ParticleEffect::new(covert_hard)).id();
        let fire_ent = app.world_mut().spawn(ParticleEffect::new(fire_hard)).id();
        app.update();

        let depth_img = app
            .world()
            .resource::<SoftParticleDepth>()
            .image
            .clone()
            .expect("active depth image");
        for (ent, expected) in [(smoke_ent, covert_soft), (fire_ent, fire_soft)] {
            assert_eq!(
                app.world().get::<ParticleEffect>(ent).unwrap().handle,
                expected
            );
            assert!(app.world().get::<SoftDepthParticle>(ent).is_some());
            assert_eq!(
                app.world().get::<EffectMaterial>(ent).unwrap().images,
                vec![depth_img.clone()]
            );
        }
    }
}
