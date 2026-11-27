//! Visual Lab CRT monitor post-process shader (ported from `ninja-master` `crt.frag`).
//!
//! When `r_expCrt 1` is effective (Visual Lab on, not `VisualPreset::Classic`, and current map not
//! opted out via `r_expDisabledMaps`), the primary 3D camera receives a [`CrtMonitor`] component.
//! Its render-world pass (`Core3dSystems::PostProcess`, after tonemapping, underwater ripple,
//! FXAA/SMAA, and CAS, and before `upscaling`) renders the curved CRT glass bezel, soft analogue
//! phosphor beam, linear-light bloom halo, luminance-widened Gaussian scanlines, and physical-pixel
//! RGB aperture grille. When off, the component is removed so the pass costs nothing.

use bevy::anti_alias::contrast_adaptive_sharpening::cas;
use bevy::anti_alias::fxaa::fxaa;
use bevy::anti_alias::smaa::smaa;
use bevy::asset::uuid_handle;
use bevy::core_pipeline::FullscreenShader;
use bevy::core_pipeline::schedule::{Core3d, Core3dSystems};
use bevy::core_pipeline::tonemapping::tonemapping;
use bevy::prelude::*;
use bevy::render::extract_component::{
    ComponentUniforms, DynamicUniformIndex, ExtractComponent, ExtractComponentPlugin,
    UniformComponentPlugin,
};
use bevy::render::render_resource::binding_types::{sampler, texture_2d, uniform_buffer};
use bevy::render::render_resource::{
    AddressMode, BindGroup, BindGroupEntries, BindGroupLayoutDescriptor, BindGroupLayoutEntries,
    BufferId, CachedRenderPipelineId, ColorTargetState, ColorWrites, FilterMode, FragmentState,
    Operations, PipelineCache, RenderPassColorAttachment, RenderPassDescriptor,
    RenderPipelineDescriptor, Sampler, SamplerBindingType, SamplerDescriptor, ShaderStages,
    ShaderType, SpecializedRenderPipeline, SpecializedRenderPipelines, TextureFormat,
    TextureSampleType, TextureViewId,
};
use bevy::render::renderer::{RenderContext, RenderDevice, ViewQuery};
use bevy::render::view::{ExtractedView, ViewTarget};
use bevy::render::{GpuResourceAppExt, Render, RenderApp, RenderStartup, RenderSystems};

use super::{CachedEffectiveVisualLab, EffectiveVisualLab, VisualLabConfig};
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::presets::RenderSettings;
use crate::render::sky::SkyPortalCamera;

/// Stable handle of the embedded `crt_monitor.wgsl` post-process shader.
pub const CRT_MONITOR_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001377");

/// Embedded CRT monitor shader source (WESL).
pub const CRT_MONITOR_SHADER_SOURCE: &str =
    include_str!("../../../assets/shaders/crt_monitor.wgsl");

/// Maximum barrel curvature factor at `r_expCrtCurvature 1.0` (matches `ninja-master` `100 * 0.0018`).
pub const CRT_MAX_CURVATURE: f32 = 0.18;

/// Default normalized curvature (`r_expCrtCurvature`, matches `ninja-master` `25%`).
pub const CRT_DEFAULT_CURVATURE: f32 = 0.25;

/// Default normalized scanlines strength (`r_expCrtScanlines`).
pub const CRT_DEFAULT_SCANLINES: f32 = 0.35;

/// Default virtual CRT vertical scanline count.
///
/// `360.0` divides 720p (2x), 1080p (3x), 1440p (4x), and 2160p (6x) cleanly so Gaussian scanlines
/// and the physical-pixel RGB aperture grille stay crisp without fractional Moiré beating, while
/// gracefully fading out in smaller windows via the shader's resolution-aware smoothstep gates.
pub const CRT_DEFAULT_BEAM_LINES: f32 = 360.0;

/// Camera component driving the CRT monitor post-process pass (also its GPU uniform).
#[derive(Component, Clone, Copy, Debug, PartialEq, Reflect, ShaderType, ExtractComponent)]
#[extract_component_filter(With<Camera>)]
#[extract_app(RenderApp)]
pub struct CrtMonitor {
    /// Barrel distortion factor (`0.0..=CRT_MAX_CURVATURE`).
    pub curvature: f32,
    /// Scanline beam narrowing (`0.0..=1.0`).
    pub scanlines: f32,
    /// Virtual CRT vertical scanline count.
    pub beam_lines: f32,
    /// Padding to 16-byte GPU uniform alignment.
    pub _pad: f32,
}

/// Resolves the CRT monitor uniform from an already-resolved [`EffectiveVisualLab`] (`None` = off).
#[must_use]
fn crt_monitor_from_effective(eff: EffectiveVisualLab) -> Option<CrtMonitor> {
    if !eff.crt {
        return None;
    }
    Some(CrtMonitor {
        curvature: eff.crt_curvature.clamp(0.0, 1.0) * CRT_MAX_CURVATURE,
        scanlines: eff.crt_scanlines.clamp(0.0, 1.0),
        beam_lines: CRT_DEFAULT_BEAM_LINES,
        _pad: 0.0,
    })
}

/// Resolves the [`CrtMonitor`] settings a camera should carry this frame (`None` = off).
#[must_use]
pub fn crt_monitor_for(
    config: &VisualLabConfig,
    settings: &RenderSettings,
    map_name: Option<&str>,
) -> Option<CrtMonitor> {
    crt_monitor_from_effective(config.effective(settings.preset, map_name))
}

/// Attaches, updates, or removes [`CrtMonitor`] on the main 3D camera.
#[allow(clippy::type_complexity)]
pub fn sync_crt_monitor_system(
    mut commands: Commands,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    mut cameras: Query<
        (Entity, Option<&mut CrtMonitor>),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
) {
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    let want = crt_monitor_from_effective(eff);
    for (entity, current) in &mut cameras {
        match (want, current) {
            (Some(next), Some(mut cur)) => {
                if *cur != next {
                    *cur = next;
                }
            }
            (Some(next), None) => {
                commands.entity(entity).insert(next);
            }
            (None, Some(_)) => {
                commands.entity(entity).remove::<CrtMonitor>();
            }
            (None, None) => {}
        }
    }
}

/// Registers the Visual Lab CRT monitor post-process pass.
#[derive(Debug, Default, Clone, Copy)]
pub struct CrtMonitorPlugin;

impl Plugin for CrtMonitorPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut shaders) = app.world_mut().get_resource_mut::<Assets<Shader>>() {
            let shader = Shader::from_wesl(
                CRT_MONITOR_SHADER_SOURCE,
                "embedded://etgold_client/crt_monitor.wesl",
            );
            let _ = shaders.insert(&CRT_MONITOR_SHADER_HANDLE, shader);
        }
        app.add_plugins((
            ExtractComponentPlugin::<CrtMonitor>::default(),
            UniformComponentPlugin::<CrtMonitor>::default(),
        ))
        .add_systems(
            PostUpdate,
            sync_crt_monitor_system.before(bevy::transform::TransformSystems::Propagate),
        );

        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app
            .init_gpu_resource::<SpecializedRenderPipelines<CrtMonitorPipeline>>()
            .add_systems(RenderStartup, init_crt_monitor_pipeline)
            .add_systems(
                Render,
                prepare_crt_monitor_pipelines.in_set(RenderSystems::Prepare),
            )
            .add_systems(
                Core3d,
                crt_monitor_pass
                    .after(tonemapping)
                    .after(fxaa)
                    .after(smaa)
                    .after(cas)
                    .in_set(Core3dSystems::PostProcess),
            );
    }
}

/// Render-world pipeline resources of the CRT monitor pass.
#[derive(Resource)]
pub struct CrtMonitorPipeline {
    layout: BindGroupLayoutDescriptor,
    sampler: Sampler,
    fullscreen_shader: FullscreenShader,
}

fn init_crt_monitor_pipeline(
    mut commands: Commands,
    render_device: Res<RenderDevice>,
    fullscreen_shader: Res<FullscreenShader>,
) {
    let layout = BindGroupLayoutDescriptor::new(
        "etgold_crt_monitor_layout",
        &BindGroupLayoutEntries::sequential(
            ShaderStages::FRAGMENT,
            (
                texture_2d(TextureSampleType::Float { filterable: true }),
                sampler(SamplerBindingType::Filtering),
                uniform_buffer::<CrtMonitor>(true),
            ),
        ),
    );
    let sampler = render_device.create_sampler(&SamplerDescriptor {
        mag_filter: FilterMode::Linear,
        min_filter: FilterMode::Linear,
        address_mode_u: AddressMode::ClampToEdge,
        address_mode_v: AddressMode::ClampToEdge,
        ..default()
    });
    commands.insert_resource(CrtMonitorPipeline {
        layout,
        sampler,
        fullscreen_shader: fullscreen_shader.clone(),
    });
}

impl SpecializedRenderPipeline for CrtMonitorPipeline {
    type Key = TextureFormat;

    fn specialize(&self, format: Self::Key) -> RenderPipelineDescriptor {
        RenderPipelineDescriptor {
            label: Some("etgold_crt_monitor".into()),
            layout: vec![self.layout.clone()],
            vertex: self.fullscreen_shader.to_vertex_state(),
            fragment: Some(FragmentState {
                shader: CRT_MONITOR_SHADER_HANDLE,
                targets: vec![Some(ColorTargetState {
                    format,
                    blend: None,
                    write_mask: ColorWrites::ALL,
                })],
                ..default()
            }),
            ..default()
        }
    }
}

/// Per-view specialized CRT monitor pipeline.
#[derive(Component)]
pub struct ViewCrtMonitorPipeline(CachedRenderPipelineId);

fn prepare_crt_monitor_pipelines(
    mut commands: Commands,
    pipeline_cache: Res<PipelineCache>,
    mut pipelines: ResMut<SpecializedRenderPipelines<CrtMonitorPipeline>>,
    pipeline: Res<CrtMonitorPipeline>,
    views: Query<(Entity, &ExtractedView), With<CrtMonitor>>,
    mut removals: RemovedComponents<CrtMonitor>,
) {
    for entity in removals.read() {
        commands.entity(entity).remove::<ViewCrtMonitorPipeline>();
    }
    for (entity, view) in &views {
        let id = pipelines.specialize(&pipeline_cache, &pipeline, view.target_format);
        commands.entity(entity).insert(ViewCrtMonitorPipeline(id));
    }
}

#[allow(clippy::type_complexity)]
fn crt_monitor_pass(
    view: ViewQuery<
        (
            &ViewTarget,
            &ViewCrtMonitorPipeline,
            &DynamicUniformIndex<CrtMonitor>,
        ),
        With<CrtMonitor>,
    >,
    crt_pipeline: Res<CrtMonitorPipeline>,
    pipeline_cache: Res<PipelineCache>,
    uniforms: Res<ComponentUniforms<CrtMonitor>>,
    mut ctx: RenderContext,
    mut cached: Local<Option<(BufferId, TextureViewId, BindGroup)>>,
) {
    let (target, pipeline, uniform_index) = view.into_inner();
    let Some(pipeline) = pipeline_cache.get_render_pipeline(pipeline.0) else {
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
        Some((b, t, bg)) if *b == buffer_id && *t == post.source.id() => bg,
        slot => {
            let bg = ctx.render_device().create_bind_group(
                "etgold_crt_monitor_bind_group",
                &pipeline_cache.get_bind_group_layout(&crt_pipeline.layout),
                &BindGroupEntries::sequential((
                    post.source,
                    &crt_pipeline.sampler,
                    uniform_binding,
                )),
            );
            &mut slot.insert((buffer_id, post.source.id(), bg)).2
        }
    };

    let pass_descriptor = RenderPassDescriptor {
        label: Some("etgold_crt_monitor"),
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
    use crate::render::presets::VisualPreset;

    fn crt_app() -> (App, Entity) {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(RenderSettings::with_preset(VisualPreset::Enhanced))
            .init_resource::<LoadedMapAssets>()
            .init_resource::<VisualLabConfig>()
            .add_plugins(CrtMonitorPlugin);
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        (app, cam)
    }

    #[test]
    fn crt_monitor_syncs_params_and_respects_classic_and_map_opt_out() {
        let (mut app, cam) = crt_app();
        app.update();
        assert!(app.world().get::<CrtMonitor>(cam).is_none());

        // Enable Visual Lab + CRT with default curvature (25%) and scanlines (35%).
        {
            let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
            cfg.enabled = true;
            cfg.crt = true;
        }
        app.update();
        let crt = *app.world().get::<CrtMonitor>(cam).expect("crt attached");
        assert!((crt.curvature - CRT_DEFAULT_CURVATURE * CRT_MAX_CURVATURE).abs() < 1e-6);
        assert!((crt.scanlines - CRT_DEFAULT_SCANLINES).abs() < 1e-6);
        assert_eq!(crt.beam_lines, CRT_DEFAULT_BEAM_LINES);

        // Live curvature & scanlines updates propagate and clamp cleanly.
        {
            let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
            cfg.crt_curvature = 1.0;
            cfg.crt_scanlines = 0.8;
        }
        app.update();
        let crt = *app.world().get::<CrtMonitor>(cam).expect("crt updated");
        assert!((crt.curvature - CRT_MAX_CURVATURE).abs() < 1e-6);
        assert!((crt.scanlines - 0.8).abs() < 1e-6);

        // Per-map opt-out removes the component cleanly.
        app.world_mut().resource_mut::<LoadedMapAssets>().map_name = Some("maps/oasis.bsp".into());
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .disabled_maps = "oasis".into();
        app.update();
        assert!(app.world().get::<CrtMonitor>(cam).is_none());

        // Clear opt-out -> re-attaches; Classic preset -> removes.
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .disabled_maps
            .clear();
        app.update();
        assert!(app.world().get::<CrtMonitor>(cam).is_some());

        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        assert!(app.world().get::<CrtMonitor>(cam).is_none());

        // Turning CRT off on Enhanced removes the component.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Enhanced);
        app.update();
        assert!(app.world().get::<CrtMonitor>(cam).is_some());

        app.world_mut().resource_mut::<VisualLabConfig>().crt = false;
        app.update();
        assert!(app.world().get::<CrtMonitor>(cam).is_none());
    }
}
