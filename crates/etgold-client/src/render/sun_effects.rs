//! Daytime sun effects (`r_expSkyAtmosphere`, graduated into `ET Gold` HDR).
//!
//! The sky shader (`q3_sky.wgsl`, `sky_eval_sun`) draws the physically motivated solar disc:
//! limb darkened, tinted by elevation-dependent atmospheric extinction, veiled by the cloud
//! deck, with aerosol and in-cloud forward-scattering glow. This module adds the screen-space
//! effects that need the rest of the frame ([`SunEffectsPost`] pass, `sun_effects.wgsl`):
//!
//! - **Crepuscular rays**: radial march toward the sun over sky-only samples, so towers, trees and
//!   ridges cut shafts through forward-scattered light (stronger in map fog / haze).
//! - **Veiling glare**: the eye / lens point-spread function of the *visible* sun, occlusion and
//!   cloud aware (measured from the scene depth and the sky radiance at the sun each frame on
//!   the GPU, no readback).
//! - **Lens ghosts**: faint chromatic reflections mirrored through the frame centre.
//!
//! Only daytime `q3map_sun` maps run it (no moon skies, night maps, underwater or Classic).

use bevy::asset::uuid_handle;
use bevy::camera::Hdr;
use bevy::core_pipeline::FullscreenShader;
use bevy::core_pipeline::schedule::{Core3d, Core3dSystems};
use bevy::core_pipeline::tonemapping::tonemapping;
use bevy::post_process::bloom::bloom;
use bevy::prelude::*;
use bevy::render::extract_component::{
    ComponentUniforms, DynamicUniformIndex, ExtractComponent, ExtractComponentPlugin,
    UniformComponentPlugin,
};
use bevy::render::render_resource::binding_types::{
    sampler, texture_2d, texture_depth_2d, texture_depth_2d_multisampled, uniform_buffer,
};
use bevy::render::render_resource::{
    BindGroup, BindGroupEntries, BindGroupLayoutDescriptor, BindGroupLayoutEntries, BufferId,
    CachedRenderPipelineId, ColorTargetState, ColorWrites, FilterMode, FragmentState, Operations,
    PipelineCache, RenderPassColorAttachment, RenderPassDescriptor, RenderPipelineDescriptor,
    Sampler, SamplerBindingType, SamplerDescriptor, ShaderStages, ShaderType,
    SpecializedRenderPipeline, SpecializedRenderPipelines, TextureFormat, TextureSampleType,
    TextureUsages, TextureViewId,
};
use bevy::render::renderer::{RenderContext, RenderDevice, ViewQuery};
use bevy::render::view::{
    ExtractedView, Msaa, ViewDepthStencilTexture, ViewTarget, prepare_view_targets,
};
use bevy::render::{GpuResourceAppExt, Render, RenderApp, RenderStartup, RenderSystems};

use super::bsp_loader::LoadedMapAssets;
use super::fog::GlobalFogState;
use super::night::NightLighting;
use super::presets::{RenderSettings, VisualPreset};
use super::sky::SkyPortalCamera;
use super::visual_lab::{
    CachedEffectiveVisualLab, VisualLabConfig, VisualLabMoodPreset, VisualLabRuntimeAssets,
};

/// Stable handle of the embedded `sun_effects.wgsl` post-process shader.
pub(crate) const SUN_EFFECTS_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("3f9d2c71-5a4e-4b8f-a1c6-00000000c5e2");

/// Embedded sun effects post-process shader source (WESL).
const SUN_EFFECTS_SHADER_SOURCE: &str = include_str!("../../assets/shaders/sun_effects.wgsl");

/// Angular radius (rad) of the drawn solar disc (mirrors `SUN_ANGULAR_RADIUS` in `q3_sky.wgsl`).
const SUN_ANGULAR_RADIUS: f32 = 0.0102;
/// Unveiled disc radiance (mirrors `SUN_DISC_RADIANCE` in `q3_sky.wgsl`).
const SUN_DISC_RADIANCE: f32 = 36.0;
/// Zenith optical depth per channel (mirrors `SUN_ZENITH_TAU` in `q3_sky.wgsl`).
const SUN_ZENITH_TAU: Vec3 = Vec3::new(0.045, 0.085, 0.175);
/// Minimum ray distance (Bevy units) treated as sky: beyond any world surface, below the
/// `SKY_FACE_RADIUS` (22800) the sky is drawn at.
const SUN_SKY_MIN_DISTANCE: f32 = 20000.0;
/// Crepuscular ray strength (additive linear HDR × sun colour for a fully unshadowed path,
/// before the phase weight).
const SUN_SHAFT_STRENGTH: f32 = 0.35;
/// Extra shaft strength when the map has global fog (light scatters in the haze).
const SUN_SHAFT_FOG_BOOST: f32 = 1.5;
/// Veiling glare strength.
const SUN_GLARE_STRENGTH: f32 = 0.55;
/// Lens ghost strength.
const SUN_GHOST_STRENGTH: f32 = 0.06;
/// Below this effective strength the pass is removed.
const SUN_EFFECTS_EPSILON: f32 = 0.02;

/// Post-process uniform of the sun effects pass (one per HDR main camera).
#[derive(Component, Clone, Copy, Debug, PartialEq, ShaderType, ExtractComponent)]
#[extract_component_filter(With<Camera>)]
#[extract_app(RenderApp)]
struct SunEffectsPost {
    /// `xyz` = unit view-space direction toward the sun, `w` = master strength.
    pub sun_view: Vec4,
    /// `rgb` = extinction-tinted sun colour (max channel 1), `a` = unveiled disc radiance.
    pub sun_color: Vec4,
    /// `x` / `y` = `tan(fov / 2)`, `z` = near plane, `w` = minimum sky ray distance.
    pub proj: Vec4,
    /// `x` = shafts, `y` = glare, `z` = ghosts, `w` = sun angular radius (rad).
    pub params: Vec4,
}

/// Kasten-Young relative optical airmass for a solar elevation of `sin_elev` (mirrors
/// `sky_sun_airmass` in `q3_sky.wgsl`).
#[must_use]
fn sun_airmass(sin_elev: f32) -> f32 {
    let h_deg = sin_elev.clamp(-1.0, 1.0).asin().to_degrees().max(0.0);
    (1.0 / (h_deg.to_radians().sin() + 0.50572 * (h_deg + 6.07995).powf(-1.6364))).min(38.0)
}

/// Map sun colour (linear) tinted by atmospheric extinction for a sun at `sin_elev`, normalized
/// to a max channel of 1 before extinction.
#[must_use]
fn extincted_sun_color(sun_color_linear: Vec3, sin_elev: f32) -> Vec3 {
    let c = if sun_color_linear.is_finite() {
        sun_color_linear.max(Vec3::ZERO)
    } else {
        Vec3::ONE
    };
    let tint = c / c.max_element().max(1e-4);
    let m = (sun_airmass(sin_elev) - 1.0).max(0.0);
    tint * Vec3::new(
        (-SUN_ZENITH_TAU.x * m).exp(),
        (-SUN_ZENITH_TAU.y * m).exp(),
        (-SUN_ZENITH_TAU.z * m).exp(),
    )
}

/// Builds the uniform for a camera at `cam` with `projection` and a sun toward `sun_dir_bevy`
/// (Bevy Y-up world space).
#[must_use]
fn build_sun_effects_post(
    strength: f32,
    shaft_scale: f32,
    cam: &GlobalTransform,
    projection: &Projection,
    sun_dir_bevy: Vec3,
    sun_color_linear: Vec3,
) -> SunEffectsPost {
    let (fov_y, aspect, near) = match projection {
        Projection::Perspective(p) => (p.fov, p.aspect_ratio, p.near),
        _ => (std::f32::consts::FRAC_PI_2, 1.0, 0.1),
    };
    let world_dir = sun_dir_bevy.normalize_or(Vec3::Y);
    let view_dir = cam
        .affine()
        .inverse()
        .transform_vector3(world_dir)
        .normalize_or(Vec3::NEG_Z);
    let tan_y = (fov_y.clamp(0.1, 3.0) * 0.5).tan();
    let tan_x = tan_y * aspect.clamp(0.1, 10.0);
    let near = if near.is_finite() {
        near.max(1e-3)
    } else {
        0.1
    };
    let strength = if strength.is_finite() {
        strength.clamp(0.0, 1.0)
    } else {
        0.0
    };
    SunEffectsPost {
        sun_view: view_dir.extend(strength),
        // ET Z-up elevation == Bevy Y-up `y`.
        sun_color: extincted_sun_color(sun_color_linear, world_dir.y).extend(SUN_DISC_RADIANCE),
        proj: Vec4::new(tan_x, tan_y, near, SUN_SKY_MIN_DISTANCE),
        params: Vec4::new(
            SUN_SHAFT_STRENGTH * shaft_scale.clamp(0.0, 4.0),
            SUN_GLARE_STRENGTH,
            SUN_GHOST_STRENGTH,
            SUN_ANGULAR_RADIUS,
        ),
    }
}

/// Effective daytime sun effect strength (`0..=1`) for the current settings and map.
#[must_use]
fn resolve_sun_effects_strength(
    settings: &RenderSettings,
    sky_atmosphere: bool,
    mood: VisualLabMoodPreset,
    has_sun: bool,
    sun_is_moon: bool,
    night_factor: f32,
    underwater: bool,
) -> f32 {
    let supported = settings.preset == VisualPreset::EtGold && settings.profile().hdr_enabled;
    if !supported
        || !sky_atmosphere
        || !has_sun
        || sun_is_moon
        || underwater
        || mood == VisualLabMoodPreset::Moonlit
    {
        return 0.0;
    }
    let day = 1.0 - super::night::night_weight(night_factor);
    (day * 256.0).round() / 256.0
}

/// Attaches / updates / removes [`SunEffectsPost`] on HDR main cameras.
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
fn sync_sun_effects_post_system(
    mut commands: Commands,
    settings: Res<RenderSettings>,
    config: Res<VisualLabConfig>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    runtime: Option<Res<VisualLabRuntimeAssets>>,
    night: Option<Res<NightLighting>>,
    fog: Option<Res<GlobalFogState>>,
    mut cameras: Query<
        (
            Entity,
            &GlobalTransform,
            &Projection,
            Has<Hdr>,
            Option<&mut SunEffectsPost>,
        ),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<super::multiview::MultiviewCamera>,
        ),
    >,
) {
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    let (has_sun, sun_is_moon, sun_dir, sun_col) = runtime
        .as_deref()
        .map_or((false, false, Vec3::Y, Vec3::ONE), |r| {
            (r.has_sun, r.sun_is_moon, r.sun_dir_bevy, r.sun_color_linear)
        });
    let underwater = fog.as_deref().is_some_and(|f| f.underwater);
    let strength = resolve_sun_effects_strength(
        &settings,
        eff.sky_atmosphere,
        eff.mood_preset,
        has_sun && sun_dir.is_finite(),
        sun_is_moon,
        night.as_deref().map_or(0.0, |n| n.night_factor),
        underwater,
    );
    let shaft_scale = if fog.as_deref().is_some_and(|f| f.map.is_some()) {
        SUN_SHAFT_FOG_BOOST
    } else {
        1.0
    };
    for (entity, cam, projection, hdr, current) in &mut cameras {
        if strength <= SUN_EFFECTS_EPSILON || !hdr {
            if current.is_some() {
                commands.entity(entity).try_remove::<SunEffectsPost>();
            }
            continue;
        }
        let next = build_sun_effects_post(strength, shaft_scale, cam, projection, sun_dir, sun_col);
        match current {
            Some(mut cur) => {
                if *cur != next {
                    *cur = next;
                }
            }
            None => {
                commands.entity(entity).try_insert(next);
            }
        }
    }
}

/// Registers the daytime sun effects post-process pass.
#[derive(Debug, Default, Clone, Copy)]
pub struct SunEffectsPlugin;

/// Register the embedded `sun_effects.wgsl` shader under [`SUN_EFFECTS_SHADER_HANDLE`].
pub(crate) fn register_sun_effects_shader(app: &mut App) {
    super::shader_reload::register_embedded_shader(
        app,
        &SUN_EFFECTS_SHADER_HANDLE,
        "sun_effects.wgsl",
        "embedded://etgold_client/sun_effects.wesl",
        super::shader_reload::ShaderKind::Wesl,
        SUN_EFFECTS_SHADER_SOURCE,
    );
}

impl Plugin for SunEffectsPlugin {
    fn build(&self, app: &mut App) {
        register_sun_effects_shader(app);
        app.add_plugins((
            ExtractComponentPlugin::<SunEffectsPost>::default(),
            UniformComponentPlugin::<SunEffectsPost>::default(),
        ))
        .add_systems(
            PostUpdate,
            sync_sun_effects_post_system.after(TransformSystems::Propagate),
        );

        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app
            .init_gpu_resource::<SpecializedRenderPipelines<SunEffectsPipeline>>()
            .add_systems(RenderStartup, init_sun_effects_pipeline)
            .add_systems(
                Render,
                configure_sun_effects_depth_usage
                    .after(prepare_view_targets)
                    .in_set(RenderSystems::PrepareViews)
                    .ambiguous_with(RenderSystems::PrepareViews),
            )
            .add_systems(
                Render,
                prepare_sun_effects_pipelines.in_set(RenderSystems::Prepare),
            )
            .add_systems(
                Core3d,
                sun_effects_pass
                    .after(bloom)
                    .before(super::night::night_lighting_pass)
                    .before(tonemapping)
                    .in_set(Core3dSystems::PostProcess),
            );
    }
}

/// Render-world pipeline resources of the sun effects pass.
#[derive(Resource)]
struct SunEffectsPipeline {
    layout: BindGroupLayoutDescriptor,
    layout_msaa: BindGroupLayoutDescriptor,
    sampler: Sampler,
    fullscreen_shader: FullscreenShader,
}

fn init_sun_effects_pipeline(
    mut commands: Commands,
    render_device: Res<RenderDevice>,
    fullscreen_shader: Res<FullscreenShader>,
) {
    let layout = BindGroupLayoutDescriptor::new(
        "etgold_sun_effects_layout",
        &BindGroupLayoutEntries::sequential(
            ShaderStages::FRAGMENT,
            (
                texture_2d(TextureSampleType::Float { filterable: true }),
                sampler(SamplerBindingType::Filtering),
                uniform_buffer::<SunEffectsPost>(true),
                texture_depth_2d(),
            ),
        ),
    );
    let layout_msaa = BindGroupLayoutDescriptor::new(
        "etgold_sun_effects_layout_msaa",
        &BindGroupLayoutEntries::sequential(
            ShaderStages::FRAGMENT,
            (
                texture_2d(TextureSampleType::Float { filterable: true }),
                sampler(SamplerBindingType::Filtering),
                uniform_buffer::<SunEffectsPost>(true),
                texture_depth_2d_multisampled(),
            ),
        ),
    );
    // Linear: the shaft march and sun taps sample between texels.
    let sampler = render_device.create_sampler(&SamplerDescriptor {
        mag_filter: FilterMode::Linear,
        min_filter: FilterMode::Linear,
        ..default()
    });
    commands.insert_resource(SunEffectsPipeline {
        layout,
        layout_msaa,
        sampler,
        fullscreen_shader: fullscreen_shader.clone(),
    });
}

/// Sun effects pipeline key: view target format and whether the scene depth is multisampled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct SunEffectsPipelineKey {
    format: TextureFormat,
    multisampled: bool,
}

impl SpecializedRenderPipeline for SunEffectsPipeline {
    type Key = SunEffectsPipelineKey;

    fn specialize(&self, key: Self::Key) -> RenderPipelineDescriptor {
        let (layout, shader_defs) = if key.multisampled {
            (self.layout_msaa.clone(), vec!["MULTISAMPLED".into()])
        } else {
            (self.layout.clone(), Vec::new())
        };
        RenderPipelineDescriptor {
            label: Some("etgold_sun_effects".into()),
            layout: vec![layout],
            vertex: self.fullscreen_shader.to_vertex_state(),
            fragment: Some(FragmentState {
                shader: SUN_EFFECTS_SHADER_HANDLE,
                shader_defs,
                targets: vec![Some(ColorTargetState {
                    format: key.format,
                    blend: None,
                    write_mask: ColorWrites::ALL,
                })],
                ..default()
            }),
            ..default()
        }
    }
}

/// Per-view specialized sun effects pipeline (and whether it expects MSAA depth).
#[derive(Component)]
struct ViewSunEffectsPipeline(CachedRenderPipelineId, bool);

/// The pass reads the main depth texture to tell sky from occluders: request `TEXTURE_BINDING`.
fn configure_sun_effects_depth_usage(mut cameras: Query<&mut Camera3d, With<SunEffectsPost>>) {
    for mut camera_3d in &mut cameras {
        let mut usages = TextureUsages::from(camera_3d.depth_texture_usages);
        if !usages.contains(TextureUsages::TEXTURE_BINDING) {
            usages |= TextureUsages::TEXTURE_BINDING;
            camera_3d.depth_texture_usages = usages.into();
        }
    }
}

fn prepare_sun_effects_pipelines(
    mut commands: Commands,
    pipeline_cache: Res<PipelineCache>,
    mut pipelines: ResMut<SpecializedRenderPipelines<SunEffectsPipeline>>,
    pipeline: Res<SunEffectsPipeline>,
    views: Query<(Entity, &ExtractedView, Option<&Msaa>), With<SunEffectsPost>>,
) {
    for (entity, view, msaa) in &views {
        let multisampled = msaa.is_some_and(|m| *m != Msaa::Off);
        let key = SunEffectsPipelineKey {
            format: view.target_format,
            multisampled,
        };
        let id = pipelines.specialize(&pipeline_cache, &pipeline, key);
        commands
            .entity(entity)
            .insert(ViewSunEffectsPipeline(id, multisampled));
    }
}

#[allow(clippy::type_complexity)]
fn sun_effects_pass(
    view: ViewQuery<
        (
            &ViewTarget,
            &ViewDepthStencilTexture,
            &ViewSunEffectsPipeline,
            &DynamicUniformIndex<SunEffectsPost>,
        ),
        With<SunEffectsPost>,
    >,
    sun_pipeline: Res<SunEffectsPipeline>,
    pipeline_cache: Res<PipelineCache>,
    uniforms: Res<ComponentUniforms<SunEffectsPost>>,
    mut ctx: RenderContext,
    mut cached: Local<Option<(BufferId, TextureViewId, TextureViewId, BindGroup)>>,
) {
    let (target, depth, view_pipeline, uniform_index) = view.into_inner();
    let depth_texture = depth.texture();
    if !depth_texture
        .usage()
        .contains(TextureUsages::TEXTURE_BINDING)
        || (depth_texture.sample_count() > 1) != view_pipeline.1
    {
        return;
    }
    let Some(depth_view) = depth.attachment.depth_stencil_views().depth_only_view() else {
        return;
    };
    let layout = if view_pipeline.1 {
        &sun_pipeline.layout_msaa
    } else {
        &sun_pipeline.layout
    };
    let Some(pipeline) = pipeline_cache.get_render_pipeline(view_pipeline.0) else {
        return;
    };
    let Some(buffer) = uniforms.buffer() else {
        return;
    };
    let Some(uniform_binding) = uniforms.binding() else {
        return;
    };
    let buffer_id = buffer.id();

    let post = target.post_process_write();
    let bind_group = match &mut *cached {
        Some((b, t, d, bg))
            if *b == buffer_id && *t == post.source.id() && *d == depth_view.id() =>
        {
            bg
        }
        slot => {
            let bg = ctx.render_device().create_bind_group(
                "etgold_sun_effects_bind_group",
                &pipeline_cache.get_bind_group_layout(layout),
                &BindGroupEntries::sequential((
                    post.source,
                    &sun_pipeline.sampler,
                    uniform_binding,
                    depth_view,
                )),
            );
            &mut slot
                .insert((buffer_id, post.source.id(), depth_view.id(), bg))
                .3
        }
    };

    let pass_descriptor = RenderPassDescriptor {
        label: Some("etgold_sun_effects"),
        color_attachments: &[Some(RenderPassColorAttachment {
            view: post.destination,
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
    pass.set_bind_group(0, bind_group, &[uniform_index.index()]);
    pass.draw(0..3, 0..1);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn airmass_is_one_at_zenith_and_bounded_at_horizon() {
        assert!((sun_airmass(1.0) - 1.0).abs() < 0.01);
        assert!(sun_airmass(0.0) > 30.0 && sun_airmass(0.0) <= 38.0);
        assert!(sun_airmass(-0.5) <= 38.0);
    }

    #[test]
    fn low_sun_reddens_while_high_sun_stays_near_neutral() {
        let high = extincted_sun_color(Vec3::ONE, 0.9);
        let low = extincted_sun_color(Vec3::ONE, 0.05);
        assert!(high.z > 0.85 && high.x > 0.95);
        assert!(low.x > low.y && low.y > low.z);
        assert!(extincted_sun_color(Vec3::splat(f32::NAN), 0.5).is_finite());
    }

    #[test]
    fn sun_ahead_of_camera_maps_to_negative_view_z() {
        let cam =
            GlobalTransform::from(Transform::from_xyz(0.0, 0.0, 0.0).looking_to(Vec3::X, Vec3::Y));
        let projection = Projection::Perspective(PerspectiveProjection {
            fov: 1.2,
            aspect_ratio: 1.6,
            near: 0.1,
            ..default()
        });
        let post = build_sun_effects_post(1.0, 1.0, &cam, &projection, Vec3::X, Vec3::ONE);
        assert!(post.sun_view.z < -0.99);
        assert_eq!(post.sun_view.w, 1.0);
    }
}
