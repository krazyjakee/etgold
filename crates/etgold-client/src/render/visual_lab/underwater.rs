//! Underwater submerged post-process (`#196` & Enhanced/Ultra underwater FX):
//! multi-octave screen-space refraction, plunge surge pulse, peripheral water-lens chromatic
//! dispersion, depth-aware Beer-Lambert spectral absorption, volumetric crepuscular sun shafts,
//! caustic shimmer, micro-motes, deep-water vignette, and post-surfacing lens water droplets.
//!
//! Active automatically whenever `r_waterQuality > 0` (`Enhanced` and `Ultra` presets) while the
//! main camera is submerged (`GlobalFogState::underwater`, `CONTENTS_WATER | CONTENTS_SLIME |
//! CONTENTS_LAVA`) or while post-surfacing lens droplets dry off (~2.2 s). Visual Lab's
//! `r_expUnderwaterFx 1` adds an extra boost on top. In `Classic` / `r_waterQuality 0`, or once
//! dry above water, [`UnderwaterLensRipple`] is removed so the pass costs nothing.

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

use super::{
    CachedEffectiveVisualLab, EffectiveVisualLab, VisualLabConfig, VisualLabRuntimeAssets,
};
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::coords::bevy_to_et_pos;
use crate::render::fog::{
    GlobalFogState, MAX_SUBMERSION_PROBE_DEPTH, MapCollision, SubmersionMedium,
    estimate_submersion_depth,
};
use crate::render::presets::RenderSettings;
use crate::render::sky::SkyPortalCamera;

/// Stable handle of the embedded `underwater_ripple.wgsl` post-process shader.
pub const UNDERWATER_RIPPLE_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001196");

/// Embedded underwater ripple shader source (WESL).
pub const UNDERWATER_RIPPLE_SHADER_SOURCE: &str =
    include_str!("../../../assets/shaders/underwater_ripple.wgsl");

/// Steady-state peak UV-space refraction amplitude at `r_waterQuality 2` (`Ultra`). Center reticle
/// is attenuated to 28% so aiming underwater stays sharp while periphery visibly refracts.
pub const UNDERWATER_RIPPLE_MAX_STRENGTH: f32 = 0.0065;

/// Extra transient refraction amplitude added right on plunging into liquid (decays over ~0.7 s).
pub const UNDERWATER_ENTRY_SURGE_STRENGTH: f32 = 0.0065;

/// Wetness cutoff below which post-surfacing lens droplets finish and the pass detaches.
pub const UNDERWATER_WETNESS_EPSILON: f32 = 0.015;

/// Camera component driving the underwater post-process pass (also its 64-byte GPU uniform).
#[derive(Component, Clone, Copy, Debug, PartialEq, Reflect, ShaderType, ExtractComponent)]
#[extract_component_filter(With<Camera>)]
#[extract_app(RenderApp)]
pub struct UnderwaterLensRipple {
    /// `x` = UV refraction amplitude, `y` = animation time (s),
    /// `z` = caustic shimmer & micro-mote strength, `w` = submersion factor (`0..1`).
    pub params0: Vec4,
    /// `rgb` = linear liquid tint (from `waterfogvars` or medium default),
    /// `a` = Beer-Lambert tint / absorption strength.
    pub tint: Vec4,
    /// `x` = peripheral chromatic dispersion, `y` = underwater vignette strength,
    /// `z` = post-surfacing lens droplet wetness (`0..1`), `w` = normalized depth (`0..1`).
    pub params1: Vec4,
    /// `xy` = screen-space light-shaft origin UV, `z` = shaft intensity (`0..1`),
    /// `w` = medium code (`0` = water, `1` = slime, `2` = lava).
    pub sun_screen: Vec4,
}

impl UnderwaterLensRipple {
    /// Zero-effect passthrough payload used while warming the render pipeline behind the loading
    /// screen (`#348`).
    #[must_use]
    pub const fn warmup_noop() -> Self {
        Self {
            params0: Vec4::ZERO,
            tint: Vec4::ZERO,
            params1: Vec4::ZERO,
            sun_screen: Vec4::ZERO,
        }
    }

    /// UV-space refraction amplitude.
    #[must_use]
    pub fn strength(&self) -> f32 {
        self.params0.x
    }

    /// Shader animation clock (seconds).
    #[must_use]
    pub fn time(&self) -> f32 {
        self.params0.y
    }

    /// Caustic shimmer strength.
    #[must_use]
    pub fn caustic(&self) -> f32 {
        self.params0.z
    }

    /// Submersion blend (`0..=1`).
    #[must_use]
    pub fn submerge(&self) -> f32 {
        self.params0.w
    }

    /// Post-surfacing lens droplet wetness (`0..=1`).
    #[must_use]
    pub fn wetness(&self) -> f32 {
        self.params1.z
    }

    /// Normalized submersion depth (`0..=1`).
    #[must_use]
    pub fn depth(&self) -> f32 {
        self.params1.w
    }

    /// Volumetric crepuscular sun-shaft intensity (`0..=1`).
    #[must_use]
    pub fn shaft_intensity(&self) -> f32 {
        self.sun_screen.z
    }
}

/// Per-camera submersion transition envelope (plunge surge, depth smoothing, surfacing droplets).
#[derive(Debug, Default, Clone, Copy)]
pub struct UnderwaterTransitionState {
    was_underwater: bool,
    last_medium: SubmersionMedium,
    entry_surge: f32,
    surface_wetness: f32,
    smoothed_depth: f32,
}

impl UnderwaterTransitionState {
    /// Advances transition envelopes for one frame and returns `(submerge, entry_surge, wetness,
    /// normalized_depth)`.
    pub fn step(
        &mut self,
        underwater: bool,
        medium: SubmersionMedium,
        raw_depth_norm: f32,
        dt: f32,
    ) -> (f32, f32, f32, f32) {
        let dt = if dt.is_finite() && dt > 0.0 {
            dt.min(0.1)
        } else {
            0.0
        };
        if underwater {
            if !self.was_underwater {
                // Fresh plunge: trigger entry refraction/bubble surge and snap initial depth.
                self.entry_surge = 1.0;
                self.surface_wetness = 0.0;
                self.smoothed_depth = raw_depth_norm.clamp(0.0, 1.0);
            } else if dt > 0.0 {
                self.entry_surge *= (-dt * 3.0).exp();
                if self.entry_surge < 0.005 {
                    self.entry_surge = 0.0;
                }
                let blend = 1.0 - (-dt * 7.0).exp();
                self.smoothed_depth +=
                    (raw_depth_norm.clamp(0.0, 1.0) - self.smoothed_depth) * blend;
            }
            self.last_medium = medium;
            self.was_underwater = true;
            (1.0, self.entry_surge, 0.0, self.smoothed_depth)
        } else {
            if self.was_underwater {
                // Surfacing from water/slime leaves dripping lens droplets; lava stays dry.
                self.surface_wetness = match self.last_medium {
                    SubmersionMedium::Water | SubmersionMedium::Slime => 1.0,
                    SubmersionMedium::Lava | SubmersionMedium::None => 0.0,
                };
                self.entry_surge = 0.0;
                self.smoothed_depth = 0.0;
            } else if dt > 0.0 && self.surface_wetness > 0.0 {
                self.surface_wetness *= (-dt * 1.15).exp();
                if self.surface_wetness < UNDERWATER_WETNESS_EPSILON {
                    self.surface_wetness = 0.0;
                }
            }
            self.was_underwater = false;
            (0.0, 0.0, self.surface_wetness, 0.0)
        }
    }

    /// Resets transient envelopes (e.g. when `r_waterQuality` is switched to `0` / `Classic`).
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Computes the screen-space sun/surface light-shaft origin UV and intensity from the current
/// camera orientation and map sun direction.
#[must_use]
pub fn compute_underwater_shaft_screen(
    camera_transform: Option<&Transform>,
    sun_dir_bevy: Option<Vec3>,
    medium: SubmersionMedium,
) -> (Vec2, f32) {
    if medium == SubmersionMedium::Lava {
        return (Vec2::new(0.5, 0.0), 0.0);
    }
    let Some(cam_tf) = camera_transform else {
        let base = if medium == SubmersionMedium::Slime {
            0.35
        } else {
            0.85
        };
        return (Vec2::new(0.5, 0.08), base);
    };
    let light_dir = match sun_dir_bevy {
        Some(sun) if sun.is_finite() && sun.y > 0.12 => sun
            .normalize_or_zero()
            .lerp(Vec3::Y, 0.35)
            .normalize_or_zero(),
        _ => Vec3::Y,
    };
    let local = cam_tf.rotation.inverse() * light_dir;
    let sx = (0.5 + local.x * 0.48).clamp(0.10, 0.90);
    // The shafts are a 2D angular pattern around this point, which only reads as light columns
    // slanting down from the surface while the convergence point stays above the top edge. Keep
    // it off-screen: on-screen (looking up) it degenerates into a pinwheel over whatever is
    // overhead (ice lid, cave roof, the surface itself).
    let sy = (0.16 - local.y * 0.28).clamp(-0.22, -0.06);
    let forward = *cam_tf.forward();
    // Brightest when looking roughly level; fades smoothly when looking down, and out entirely
    // when looking up along the shafts (the rendered water surface carries that view).
    let up_t = ((forward.y - 0.40) / 0.38).clamp(0.0, 1.0);
    let up_fade = 1.0 - up_t * up_t * (3.0 - 2.0 * up_t);
    let pitch_vis = ((forward.y + 0.65) / 0.85).clamp(0.0, 1.0) * up_fade;
    let align_vis = ((-local.z + 0.55) / 1.35).clamp(0.28, 1.0);
    let medium_scale = if medium == SubmersionMedium::Slime {
        0.42
    } else {
        1.0
    };
    (Vec2::new(sx, sy), pitch_vis * align_vis * medium_scale)
}

/// Resolves the underwater post-process uniform for the current frame (`None` = no pass).
#[allow(clippy::too_many_arguments)]
#[must_use]
fn build_underwater_ripple(
    eff: EffectiveVisualLab,
    settings: &RenderSettings,
    fog: &GlobalFogState,
    time: f32,
    submerge: f32,
    entry_surge: f32,
    wetness: f32,
    depth_norm: f32,
    sun_uv: Vec2,
    shaft_intensity: f32,
) -> Option<UnderwaterLensRipple> {
    let water_quality = settings.water_quality();
    if water_quality <= 0.0 {
        return None;
    }
    if submerge <= 1e-4 && wetness < UNDERWATER_WETNESS_EPSILON {
        return None;
    }

    let medium = if fog.underwater {
        fog.active_medium()
    } else {
        SubmersionMedium::Water
    };
    let q = water_quality.clamp(0.0, 1.0);
    // Keep Enhanced (`0.55`) rich and unmistakable while Ultra (`1.0`) pushes full fidelity.
    let q_curve = 0.62 + 0.38 * q;
    let vl_boost = if eff.underwater_fx { 1.18 } else { 1.0 };

    let tint_srgb = match medium {
        SubmersionMedium::Slime | SubmersionMedium::Lava => medium.default_tint_srgb(),
        SubmersionMedium::Water | SubmersionMedium::None => {
            fog.water.map_or(medium.default_tint_srgb(), |w| {
                w.color.clamp(Vec3::splat(0.04), Vec3::ONE)
            })
        }
    };
    let lin = Color::srgb(tint_srgb.x, tint_srgb.y, tint_srgb.z).to_linear();
    let tint_lin = Vec3::new(lin.red, lin.green, lin.blue);

    let tint_mix = match medium {
        SubmersionMedium::Water | SubmersionMedium::None => 0.16 + 0.08 * depth_norm,
        SubmersionMedium::Slime => 0.24 + 0.10 * depth_norm,
        SubmersionMedium::Lava => 0.30 + 0.12 * depth_norm,
    };
    let base_strength = UNDERWATER_RIPPLE_MAX_STRENGTH * q_curve * vl_boost;
    let strength =
        (base_strength + UNDERWATER_ENTRY_SURGE_STRENGTH * entry_surge * q_curve) * submerge;
    let caustic = (0.18 * q_curve * vl_boost).min(0.32) * submerge;
    let chromatic = (0.0026 + 0.0038 * entry_surge) * q_curve * submerge;
    let vignette = match medium {
        SubmersionMedium::Water | SubmersionMedium::None => 0.36 * q_curve,
        SubmersionMedium::Slime => 0.44 * q_curve,
        SubmersionMedium::Lava => 0.48 * q_curve,
    };
    let medium_code = match medium {
        SubmersionMedium::Water | SubmersionMedium::None => 0.0,
        SubmersionMedium::Slime => 1.0,
        SubmersionMedium::Lava => 2.0,
    };

    Some(UnderwaterLensRipple {
        params0: Vec4::new(strength, time, caustic, submerge),
        tint: tint_lin.extend(tint_mix),
        params1: Vec4::new(
            chromatic,
            vignette,
            wetness * q_curve,
            depth_norm.clamp(0.0, 1.0),
        ),
        sun_screen: Vec4::new(
            sun_uv.x,
            sun_uv.y,
            (shaft_intensity * q_curve * vl_boost).clamp(0.0, 1.25) * submerge,
            medium_code,
        ),
    })
}

/// Resolves the steady-state underwater post-process uniform for `fog` (`None` = no pass).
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
    let eff = config.effective(settings.preset, map_name);
    let medium = fog.active_medium();
    let (sun_uv, shaft) = compute_underwater_shaft_screen(None, None, medium);
    build_underwater_ripple(eff, settings, fog, time, 1.0, 0.0, 0.0, 0.25, sun_uv, shaft)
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
    runtime: Option<Res<VisualLabRuntimeAssets>>,
    collision: Option<Res<MapCollision>>,
    fog_state: Res<GlobalFogState>,
    mut cameras: Query<
        (
            Entity,
            Option<&Transform>,
            Option<&mut UnderwaterLensRipple>,
        ),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut transition: Local<UnderwaterTransitionState>,
) {
    let water_quality = settings.water_quality();
    if water_quality <= 0.0 {
        transition.clear();
        for (entity, _, current) in &mut cameras {
            if current.is_some() {
                commands.entity(entity).remove::<UnderwaterLensRipple>();
            }
        }
        return;
    }

    let first_cam_tf = cameras.iter().next().and_then(|(_, tf, _)| tf.copied());
    let raw_depth_norm = if fog_state.underwater {
        if let (Some(surface_y), Some(tf)) = (fog_state.water_surface_y, first_cam_tf.as_ref()) {
            let depth = (surface_y - tf.translation.y).clamp(0.0, MAX_SUBMERSION_PROBE_DEPTH);
            (depth / MAX_SUBMERSION_PROBE_DEPTH).clamp(0.0, 1.0)
        } else {
            match (
                collision.as_deref().and_then(|c| c.clip.as_ref()),
                first_cam_tf.as_ref(),
            ) {
                (Some(clip), Some(tf)) => {
                    let depth = estimate_submersion_depth(clip, bevy_to_et_pos(tf.translation));
                    (depth / MAX_SUBMERSION_PROBE_DEPTH).clamp(0.0, 1.0)
                }
                _ => 0.25,
            }
        }
    } else {
        0.0
    };

    let medium = fog_state.active_medium();
    let (submerge, entry_surge, wetness, depth_norm) = transition.step(
        fog_state.underwater,
        medium,
        raw_depth_norm,
        time.delta_secs(),
    );

    let want = if submerge > 1e-4 || wetness >= UNDERWATER_WETNESS_EPSILON {
        let eff = CachedEffectiveVisualLab::resolve(
            cached_eff.as_deref(),
            &config,
            &settings,
            &loaded_map,
        );
        let sun_dir = runtime
            .as_deref()
            .filter(|r| r.has_sun)
            .map(|r| r.sun_dir_bevy);
        let (sun_uv, shaft) =
            compute_underwater_shaft_screen(first_cam_tf.as_ref(), sun_dir, medium);
        build_underwater_ripple(
            eff,
            &settings,
            &fog_state,
            time.elapsed_secs_wrapped(),
            submerge,
            entry_surge,
            wetness,
            depth_norm,
            sun_uv,
            shaft,
        )
    } else {
        None
    };

    for (entity, _, current) in &mut cameras {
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
    use std::time::Duration;

    use super::*;
    use crate::render::fog::{FogMode, FogSpec};
    use crate::render::presets::VisualPreset;

    fn ripple_app() -> (App, Entity) {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(bevy::time::TimeUpdateStrategy::ManualDuration(
                Duration::from_millis(80),
            ))
            .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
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
            .insert_resource(VisualLabConfig::default())
            .add_plugins(UnderwaterLensRipplePlugin);
        let cam = app
            .world_mut()
            .spawn((Camera3d::default(), Transform::IDENTITY))
            .id();
        (app, cam)
    }

    fn set_underwater(app: &mut App, on: bool) {
        let mut fog = app.world_mut().resource_mut::<GlobalFogState>();
        fog.underwater = on;
        fog.submersion_medium = if on {
            SubmersionMedium::Water
        } else {
            SubmersionMedium::None
        };
    }

    #[test]
    fn ripple_works_in_enhanced_by_default_and_handles_surfacing_droplets() {
        let (mut app, cam) = ripple_app();
        app.update();
        assert!(app.world().get::<UnderwaterLensRipple>(cam).is_none());

        // Submerge in default Enhanced preset (Visual Lab OFF): active with plunge surge,
        // waterfogvars tint, crepuscular shafts, and peripheral optics.
        set_underwater(&mut app, true);
        app.update();
        let r = *app
            .world()
            .get::<UnderwaterLensRipple>(cam)
            .expect("ripple active in Enhanced");
        assert!(r.strength() > 0.0);
        assert_eq!(r.submerge(), 1.0);
        assert!(r.shaft_intensity() > 0.0);
        let expected_lin = Color::srgb(0.1, 0.3, 0.2).to_linear();
        let expected_tint = Vec3::new(expected_lin.red, expected_lin.green, expected_lin.blue);
        assert!((r.tint.truncate() - expected_tint).length() < 1e-6);

        // Surfacing transitions smoothly to lens droplets (`submerge == 0`, `wetness > 0`).
        set_underwater(&mut app, false);
        app.update();
        let wet = *app
            .world()
            .get::<UnderwaterLensRipple>(cam)
            .expect("surfacing droplets active");
        assert_eq!(wet.submerge(), 0.0);
        assert!(wet.wetness() > 0.0);

        // Advancing time dries the lens and removes the component completely.
        for _ in 0..60 {
            app.update();
        }
        assert!(app.world().get::<UnderwaterLensRipple>(cam).is_none());

        // `r_waterQuality 0` and Classic disable it even while submerged.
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
            .caustic();
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .water_quality = Some(2);
        app.update();
        let r2 = app
            .world()
            .get::<UnderwaterLensRipple>(cam)
            .unwrap()
            .caustic();
        assert!(r2 > r1);

        // Visual Lab `r_expUnderwaterFx` boosts intensity further on top of Enhanced/Ultra.
        app.world_mut().resource_mut::<VisualLabConfig>().enabled = true;
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .underwater_fx = true;
        app.update();
        let r_vl = app
            .world()
            .get::<UnderwaterLensRipple>(cam)
            .unwrap()
            .caustic();
        assert!(r_vl > r2);

        // Classic disables the post-process completely.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        assert!(app.world().get::<UnderwaterLensRipple>(cam).is_none());
    }
}
