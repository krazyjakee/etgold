//! Visual Lab underwater lens ripple (`#196`): a real screen-space refraction post-process.
//!
//! While the main camera is submerged (`GlobalFogState::underwater`, ET `CONTENTS_WATER`) and
//! `r_expUnderwaterFx 1` is effective (Visual Lab on, not Classic, not opted out), the camera gets
//! an [`UnderwaterLensRipple`] component. Its render-world pass (`Core3d` post-process, after
//! tonemapping and before FXAA / SMAA / CAS) re-samples the view target with a gentle, edge-weighted
//! travelling-wave UV offset plus a faint caustic shimmer tinted by `waterfogvars`. The component
//! is removed the frame the camera leaves the water, with `r_waterQuality 0`, or when the feature
//! is off, so the pass (and its pipeline) costs nothing outside the water.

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
    BindGroup, BindGroupEntries, BindGroupLayoutDescriptor, BindGroupLayoutEntries, BufferId,
    CachedRenderPipelineId, ColorTargetState, ColorWrites, FilterMode, FragmentState, Operations,
    PipelineCache, RenderPassColorAttachment, RenderPassDescriptor, RenderPipelineDescriptor,
    Sampler, SamplerBindingType, SamplerDescriptor, ShaderStages, ShaderType,
    SpecializedRenderPipeline, SpecializedRenderPipelines, TextureFormat, TextureSampleType,
    TextureViewId,
};
use bevy::render::renderer::{RenderContext, RenderDevice, ViewQuery};
use bevy::render::view::{ExtractedView, ViewTarget};
use bevy::render::{GpuResourceAppExt, Render, RenderApp, RenderStartup, RenderSystems};

use super::{CachedEffectiveVisualLab, EffectiveVisualLab, VisualLabConfig};
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::fog::GlobalFogState;
use crate::render::presets::RenderSettings;
use crate::render::sky::SkyPortalCamera;

/// Stable handle of the embedded `underwater_ripple.wgsl` post-process shader.
pub const UNDERWATER_RIPPLE_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001196");

/// Embedded underwater ripple shader source (WESL).
pub const UNDERWATER_RIPPLE_SHADER_SOURCE: &str =
    include_str!("../../../assets/shaders/underwater_ripple.wgsl");

/// Peak UV-space refraction offset at `r_waterQuality 2` (a few pixels at 1080p): subtle enough
/// that swimming navigation and aiming stay readable.
pub const UNDERWATER_RIPPLE_MAX_STRENGTH: f32 = 0.004;

/// Camera component driving the underwater lens ripple pass (also its GPU uniform).
#[derive(Component, Clone, Copy, Debug, PartialEq, Reflect, ShaderType, ExtractComponent)]
#[extract_component_filter(With<Camera>)]
#[extract_app(RenderApp)]
pub struct UnderwaterLensRipple {
    /// UV-space refraction amplitude (`0..=UNDERWATER_RIPPLE_MAX_STRENGTH`).
    pub strength: f32,
    /// Animation time (seconds).
    pub time: f32,
    /// Caustic shimmer amount (`0..1`).
    pub caustic: f32,
    /// Padding.
    pub _pad: f32,
    /// `rgb` = water tint (linear space, from `waterfogvars`), `a` = tint mix.
    pub tint: Vec4,
}

/// Resolves the ripple a camera should carry this frame from an already-resolved
/// [`EffectiveVisualLab`] (`None` = no pass).
#[must_use]
fn underwater_ripple_from_effective(
    eff: EffectiveVisualLab,
    settings: &RenderSettings,
    fog: &GlobalFogState,
    time: f32,
) -> Option<UnderwaterLensRipple> {
    if !fog.underwater || !eff.underwater_fx {
        return None;
    }
    let water_quality = settings.water_quality();
    if water_quality <= 0.0 {
        return None;
    }
    let tint = fog.water.map_or(Vec3::new(0.12, 0.32, 0.42), |w| {
        w.color.clamp(Vec3::splat(0.05), Vec3::ONE)
    });
    let lin = Color::srgb(tint.x, tint.y, tint.z).to_linear();
    let tint_lin = Vec3::new(lin.red, lin.green, lin.blue);
    Some(UnderwaterLensRipple {
        strength: UNDERWATER_RIPPLE_MAX_STRENGTH * water_quality.clamp(0.0, 1.0),
        time,
        caustic: 0.10 * water_quality,
        _pad: 0.0,
        tint: tint_lin.extend(0.06),
    })
}

/// Resolves the ripple a camera should carry this frame (`None` = no pass).
#[must_use]
pub fn underwater_ripple_for(
    config: &VisualLabConfig,
    settings: &RenderSettings,
    map_name: Option<&str>,
    fog: &GlobalFogState,
    time: f32,
) -> Option<UnderwaterLensRipple> {
    if !fog.underwater {
        return None;
    }
    underwater_ripple_from_effective(
        config.effective(settings.preset, map_name),
        settings,
        fog,
        time,
    )
}

/// Attaches / updates / removes [`UnderwaterLensRipple`] on the main camera (`#196`).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn sync_underwater_lens_ripple_system(
    mut commands: Commands,
    time: Res<Time>,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    fog_state: Res<GlobalFogState>,
    mut cameras: Query<
        (Entity, Option<&mut UnderwaterLensRipple>),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
) {
    let want = if fog_state.underwater {
        let eff = CachedEffectiveVisualLab::resolve(
            cached_eff.as_deref(),
            &config,
            &settings,
            &loaded_map,
        );
        underwater_ripple_from_effective(eff, &settings, &fog_state, time.elapsed_secs_wrapped())
    } else {
        None
    };
    for (entity, current) in &mut cameras {
        match (want, current) {
            (Some(next), Some(mut cur)) => {
                *cur = next;
            }
            (Some(next), None) => {
                commands.entity(entity).insert(next);
            }
            (None, Some(_)) => {
                commands.entity(entity).remove::<UnderwaterLensRipple>();
            }
            (None, None) => {}
        }
    }
}

/// Registers the underwater lens ripple post-process (`#196`).
#[derive(Debug, Default, Clone, Copy)]
pub struct UnderwaterLensRipplePlugin;

impl Plugin for UnderwaterLensRipplePlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut shaders) = app.world_mut().get_resource_mut::<Assets<Shader>>() {
            let shader = Shader::from_wesl(
                UNDERWATER_RIPPLE_SHADER_SOURCE,
                "embedded://etgold_client/underwater_ripple.wesl",
            );
            let _ = shaders.insert(&UNDERWATER_RIPPLE_SHADER_HANDLE, shader);
        }
        app.add_plugins((
            ExtractComponentPlugin::<UnderwaterLensRipple>::default(),
            UniformComponentPlugin::<UnderwaterLensRipple>::default(),
        ))
        .add_systems(
            PostUpdate,
            sync_underwater_lens_ripple_system
                .after(crate::render::fog::update_underwater_system)
                .before(bevy::transform::TransformSystems::Propagate),
        );

        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app
            .init_gpu_resource::<SpecializedRenderPipelines<UnderwaterRipplePipeline>>()
            .add_systems(RenderStartup, init_underwater_ripple_pipeline)
            .add_systems(
                Render,
                prepare_underwater_ripple_pipelines.in_set(RenderSystems::Prepare),
            )
            .add_systems(
                Core3d,
                underwater_ripple_pass
                    .after(tonemapping)
                    .before(bevy::anti_alias::fxaa::fxaa)
                    .before(bevy::anti_alias::smaa::smaa)
                    .in_set(Core3dSystems::PostProcess),
            );
    }
}

/// Render-world pipeline resources of the ripple pass.
#[derive(Resource)]
pub struct UnderwaterRipplePipeline {
    layout: BindGroupLayoutDescriptor,
    sampler: Sampler,
    fullscreen_shader: FullscreenShader,
}

fn init_underwater_ripple_pipeline(
    mut commands: Commands,
    render_device: Res<RenderDevice>,
    fullscreen_shader: Res<FullscreenShader>,
) {
    let layout = BindGroupLayoutDescriptor::new(
        "etgold_underwater_ripple_layout",
        &BindGroupLayoutEntries::sequential(
            ShaderStages::FRAGMENT,
            (
                texture_2d(TextureSampleType::Float { filterable: true }),
                sampler(SamplerBindingType::Filtering),
                uniform_buffer::<UnderwaterLensRipple>(true),
            ),
        ),
    );
    let sampler = render_device.create_sampler(&SamplerDescriptor {
        mag_filter: FilterMode::Linear,
        min_filter: FilterMode::Linear,
        ..default()
    });
    commands.insert_resource(UnderwaterRipplePipeline {
        layout,
        sampler,
        fullscreen_shader: fullscreen_shader.clone(),
    });
}

impl SpecializedRenderPipeline for UnderwaterRipplePipeline {
    type Key = TextureFormat;

    fn specialize(&self, format: Self::Key) -> RenderPipelineDescriptor {
        RenderPipelineDescriptor {
            label: Some("etgold_underwater_ripple".into()),
            layout: vec![self.layout.clone()],
            vertex: self.fullscreen_shader.to_vertex_state(),
            fragment: Some(FragmentState {
                shader: UNDERWATER_RIPPLE_SHADER_HANDLE,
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

/// Per-view specialized ripple pipeline.
#[derive(Component)]
pub struct ViewUnderwaterRipplePipeline(CachedRenderPipelineId);

fn prepare_underwater_ripple_pipelines(
    mut commands: Commands,
    pipeline_cache: Res<PipelineCache>,
    mut pipelines: ResMut<SpecializedRenderPipelines<UnderwaterRipplePipeline>>,
    pipeline: Res<UnderwaterRipplePipeline>,
    views: Query<(Entity, &ExtractedView), With<UnderwaterLensRipple>>,
) {
    for (entity, view) in &views {
        let id = pipelines.specialize(&pipeline_cache, &pipeline, view.target_format);
        commands
            .entity(entity)
            .insert(ViewUnderwaterRipplePipeline(id));
    }
}

#[allow(clippy::type_complexity)]
fn underwater_ripple_pass(
    view: ViewQuery<
        (
            &ViewTarget,
            &ViewUnderwaterRipplePipeline,
            &DynamicUniformIndex<UnderwaterLensRipple>,
        ),
        With<UnderwaterLensRipple>,
    >,
    ripple_pipeline: Res<UnderwaterRipplePipeline>,
    pipeline_cache: Res<PipelineCache>,
    uniforms: Res<ComponentUniforms<UnderwaterLensRipple>>,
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
                "etgold_underwater_ripple_bind_group",
                &pipeline_cache.get_bind_group_layout(&ripple_pipeline.layout),
                &BindGroupEntries::sequential((
                    post.source,
                    &ripple_pipeline.sampler,
                    uniform_binding,
                )),
            );
            &mut slot.insert((buffer_id, post.source.id(), bg)).2
        }
    };

    let pass_descriptor = RenderPassDescriptor {
        label: Some("etgold_underwater_ripple"),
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
    use crate::render::fog::{FogMode, FogSpec};
    use crate::render::presets::VisualPreset;

    fn ripple_app() -> (App, Entity) {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(RenderSettings::with_preset(VisualPreset::Enhanced))
            .init_resource::<LoadedMapAssets>()
            .insert_resource(GlobalFogState {
                water: Some(FogSpec {
                    color: Vec3::new(0.1, 0.3, 0.2),
                    mode: FogMode::Linear {
                        start: 0.0,
                        end: 300.0,
                    },
                }),
                ..Default::default()
            })
            .insert_resource(VisualLabConfig {
                enabled: true,
                underwater_fx: true,
                ..Default::default()
            })
            .add_plugins(UnderwaterLensRipplePlugin);
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        (app, cam)
    }

    fn set_underwater(app: &mut App, on: bool) {
        app.world_mut().resource_mut::<GlobalFogState>().underwater = on;
    }

    #[test]
    fn ripple_follows_underwater_transitions_and_water_quality() {
        let (mut app, cam) = ripple_app();
        app.update();
        assert!(app.world().get::<UnderwaterLensRipple>(cam).is_none());

        // Submerge: the pass is attached, tinted from `waterfogvars`, subtle amplitude.
        set_underwater(&mut app, true);
        app.update();
        let r = *app
            .world()
            .get::<UnderwaterLensRipple>(cam)
            .expect("ripple");
        assert!(r.strength > 0.0 && r.strength <= UNDERWATER_RIPPLE_MAX_STRENGTH);
        let expected_lin = Color::srgb(0.1, 0.3, 0.2).to_linear();
        let expected_tint = Vec3::new(expected_lin.red, expected_lin.green, expected_lin.blue);
        assert!((r.tint.truncate() - expected_tint).length() < 1e-6);
        assert!(r.tint.w < 0.1);
        app.update();
        assert!(app.world().get::<UnderwaterLensRipple>(cam).unwrap().time >= r.time);

        // Surface: removed the same frame.
        set_underwater(&mut app, false);
        app.update();
        assert!(app.world().get::<UnderwaterLensRipple>(cam).is_none());

        // `r_waterQuality 0` disables it even while submerged.
        set_underwater(&mut app, true);
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .water_quality = Some(0);
        app.update();
        assert!(app.world().get::<UnderwaterLensRipple>(cam).is_none());
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .water_quality = Some(1);
        app.update();
        let r1 = app
            .world()
            .get::<UnderwaterLensRipple>(cam)
            .unwrap()
            .strength;
        assert!(r1 > 0.0 && r1 < UNDERWATER_RIPPLE_MAX_STRENGTH);

        // Feature off, then Classic: no pass.
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .underwater_fx = false;
        app.update();
        assert!(app.world().get::<UnderwaterLensRipple>(cam).is_none());
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .underwater_fx = true;
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        assert!(app.world().get::<UnderwaterLensRipple>(cam).is_none());
    }
}
