//! Visual Lab screen-space contact shadows (`#313`, `r_expContactShadows`): a short
//! depth-prepass raymarch along the view-space sun direction to ground small props, terrain
//! seams, sandbags, railings, and character boots where CSM cascade resolution alone cannot
//! resolve tight contact occlusion.
//!
//! While `r_expContactShadows 1` is effective (Visual Lab on, not Classic, not opted out) AND
//! the loaded map has a `q3map_sun` AND directional shadows are enabled (`r_shadowQuality > 0`),
//! the main 3D camera gets a [`ContactShadowsSettings`] component. Its render-world pass runs
//! in `Core3d` (`Core3dSystems::MainPass`, right after `main_transparent_pass_3d` and strictly
//! before `volumetric_fog`, `Core3dSystems::EarlyPostProcess` / TAA, motion blur, bloom, and
//! tonemapping) on the view target via `post_process_write()`, reading
//! `ViewPrepassTextures::depth_only_view()` with single-sampled and `MULTISAMPLED` specialization
//! and Bevy's TAA-jittered `ViewUniform` projection matrices (`#368`). When disabled or bypassed,
//! the component is removed cleanly so the pass costs nothing.

use bevy::asset::uuid_handle;
use bevy::core_pipeline::FullscreenShader;
use bevy::core_pipeline::core_3d::main_transparent_pass_3d;
use bevy::core_pipeline::prepass::ViewPrepassTextures;
use bevy::core_pipeline::schedule::{Core3d, Core3dSystems};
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
    TextureViewId,
};
use bevy::render::renderer::{RenderContext, RenderDevice, ViewQuery};
use bevy::render::view::{ExtractedView, ViewTarget, ViewUniform, ViewUniformOffset, ViewUniforms};
use bevy::render::{GpuResourceAppExt, Render, RenderApp, RenderStartup, RenderSystems};

use super::{
    CachedEffectiveVisualLab, EffectiveVisualLab, VisualLabConfig, VisualLabRuntimeAssets,
};
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::presets::RenderSettings;
use crate::render::sky::SkyPortalCamera;

/// Stable handle of the embedded `contact_shadows.wgsl` post-process shader (`#313`).
pub const CONTACT_SHADOWS_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001313");

/// Embedded screen-space contact shadows shader source (WESL).
pub const CONTACT_SHADOWS_SHADER_SOURCE: &str =
    include_str!("../../../assets/shaders/contact_shadows.wgsl");

/// Default peak shadow darkening factor (subtle; never crushes blacks).
pub const DEFAULT_CONTACT_SHADOW_STRENGTH: f32 = 0.38;

/// Base view-space ray length in Quake units (tight contact reach for boots, sandbags, curbs).
pub const DEFAULT_CONTACT_SHADOW_RAY_LENGTH: f32 = 18.0;

/// Base occluder thickness in Quake units for silhouette-halo rejection.
pub const DEFAULT_CONTACT_SHADOW_THICKNESS: f32 = 10.0;

/// Distance (Quake units) beyond which screen-space contact shadows fade out completely.
pub const DEFAULT_CONTACT_SHADOW_MAX_DISTANCE: f32 = 600.0;

/// Linear view-depth cutoff (Quake units) excluding the depth-compressed first-person viewmodel.
pub const CONTACT_SHADOW_VIEWMODEL_NEAR_DEPTH: f32 = 24.0;

/// Base linear depth bias (Quake units) preventing flat-surface self-shadowing acne.
pub const DEFAULT_CONTACT_SHADOW_DEPTH_BIAS: f32 = 1.2;

/// Number of screen-space raymarch steps (`<= 10` for 144-FPS frame-time budget).
pub const DEFAULT_CONTACT_SHADOW_STEPS: u32 = 8;

/// Camera component driving the screen-space contact shadows pass (also its GPU uniform).
#[derive(Component, Clone, Copy, Debug, PartialEq, Reflect, ShaderType, ExtractComponent)]
#[extract_component_filter(With<Camera>)]
#[extract_app(RenderApp)]
pub struct ContactShadowsSettings {
    /// `xyz` = normalized direction toward the sun in camera view space; `w` = shadow strength.
    pub sun_dir_view_and_strength: Vec4,
    /// `x` = base ray length, `y` = thickness, `z` = max distance, `w` = viewmodel near cutoff
    /// (all in Quake units).
    pub ray_params: Vec4,
    /// `x` = base linear depth bias, `y` = raymarch step count (`<= 10`), `z/w` = reserved.
    pub bias_and_steps: Vec4,
    /// Camera projection matrix (`clip_from_view`, infinite reverse-Z).
    pub clip_from_view: Mat4,
    /// Inverse projection matrix (`view_from_clip`) for view-space reconstruction.
    pub view_from_clip: Mat4,
}

/// Resolves [`ContactShadowsSettings`] from an already-resolved [`EffectiveVisualLab`] (`#337`),
/// optionally reusing `cached_view_from_clip` when the projection matrix is unchanged.
#[must_use]
fn contact_shadows_from_effective(
    eff: EffectiveVisualLab,
    settings: &RenderSettings,
    runtime: &VisualLabRuntimeAssets,
    camera_transform: &GlobalTransform,
    clip_from_view: Mat4,
    cached_view_from_clip: Option<Mat4>,
) -> Option<ContactShadowsSettings> {
    if !eff.contact_shadows || !runtime.has_sun {
        return None;
    }
    let profile = settings.profile();
    if !profile.directional_shadows || settings.overrides.shadow_quality == Some(0) {
        return None;
    }
    if !clip_from_view.is_finite() {
        return None;
    }
    let view_from_clip = match cached_view_from_clip {
        Some(inv) if inv.is_finite() => inv,
        _ => {
            let inv = clip_from_view.inverse();
            if !inv.is_finite() {
                return None;
            }
            inv
        }
    };

    let sun_dir_world = runtime.sun_dir_bevy.normalize_or(Vec3::Y);
    let sun_dir_view =
        (camera_transform.rotation().inverse() * sun_dir_world).normalize_or(Vec3::Y);

    Some(ContactShadowsSettings {
        sun_dir_view_and_strength: sun_dir_view.extend(DEFAULT_CONTACT_SHADOW_STRENGTH),
        ray_params: Vec4::new(
            DEFAULT_CONTACT_SHADOW_RAY_LENGTH,
            DEFAULT_CONTACT_SHADOW_THICKNESS,
            DEFAULT_CONTACT_SHADOW_MAX_DISTANCE,
            CONTACT_SHADOW_VIEWMODEL_NEAR_DEPTH,
        ),
        bias_and_steps: Vec4::new(
            DEFAULT_CONTACT_SHADOW_DEPTH_BIAS,
            DEFAULT_CONTACT_SHADOW_STEPS as f32,
            0.0,
            0.0,
        ),
        clip_from_view,
        view_from_clip,
    })
}

/// Resolves the [`ContactShadowsSettings`] a main camera should carry this frame (`None` = pass
/// disabled or auto-bypassed).
///
/// Auto-bypasses when Visual Lab is off, on `VisualPreset::Classic`, on `r_expDisabledMaps`,
/// when `r_expContactShadows == 0`, when the map has no `q3map_sun`, or when directional shadows
/// are disabled (`r_shadowQuality 0` or preset without directional shadows).
#[must_use]
pub fn contact_shadows_for(
    config: &VisualLabConfig,
    settings: &RenderSettings,
    map_name: Option<&str>,
    runtime: &VisualLabRuntimeAssets,
    camera_transform: &GlobalTransform,
    clip_from_view: Mat4,
) -> Option<ContactShadowsSettings> {
    let eff = config.effective(settings.preset, map_name);
    contact_shadows_from_effective(
        eff,
        settings,
        runtime,
        camera_transform,
        clip_from_view,
        None,
    )
}

/// Cached inputs for [`sync_contact_shadows_system`] (`#337`) so unchanged frames skip
/// `Mat4::inverse()` and `Quat::inverse()`.
#[derive(Default)]
pub struct ContactShadowsSyncCache {
    was_enabled: bool,
    last_sun: Option<(bool, Vec3)>,
}

/// Attaches, updates, or removes [`ContactShadowsSettings`] on the main 3D camera (`#313`).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn sync_contact_shadows_system(
    mut commands: Commands,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    runtime: Res<VisualLabRuntimeAssets>,
    mut cameras: Query<
        (
            Entity,
            Option<Ref<Camera>>,
            Option<Ref<Projection>>,
            Option<Ref<GlobalTransform>>,
            Option<&mut ContactShadowsSettings>,
        ),
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut cache: Local<ContactShadowsSyncCache>,
) {
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    let profile = settings.profile();
    let enabled = eff.contact_shadows
        && runtime.has_sun
        && profile.directional_shadows
        && settings.overrides.shadow_quality != Some(0);

    if !enabled {
        for (entity, _, _, _, current) in &mut cameras {
            if current.is_some() {
                commands.entity(entity).remove::<ContactShadowsSettings>();
            }
        }
        cache.was_enabled = false;
        cache.last_sun = None;
        return;
    }

    let sun_dir_world = runtime.sun_dir_bevy.normalize_or(Vec3::Y);
    let global_changed = !cache.was_enabled
        || cache.last_sun != Some((runtime.has_sun, sun_dir_world))
        || config.is_changed()
        || settings.is_changed()
        || loaded_map.is_changed()
        || runtime.is_changed()
        || cached_eff.as_ref().is_some_and(|c| c.is_changed());
    cache.was_enabled = true;
    cache.last_sun = Some((runtime.has_sun, sun_dir_world));

    let default_proj = Projection::default();
    for (entity, camera, projection, transform, current) in &mut cameras {
        let camera_changed = camera.as_ref().is_some_and(|c| c.is_changed())
            || projection.as_ref().is_some_and(|p| p.is_changed())
            || transform.as_ref().is_some_and(|t| t.is_changed());
        if !global_changed && !camera_changed && current.is_some() {
            continue;
        }
        let clip_from_view = camera
            .as_deref()
            .map(Camera::clip_from_view)
            .filter(|m| *m != Mat4::IDENTITY && m.is_finite())
            .unwrap_or_else(|| {
                projection
                    .as_deref()
                    .unwrap_or(&default_proj)
                    .get_clip_from_view()
            });
        let cached_inv = current
            .as_deref()
            .filter(|cur| cur.clip_from_view == clip_from_view && cur.view_from_clip.is_finite())
            .map(|cur| cur.view_from_clip);
        let tf = transform
            .as_deref()
            .copied()
            .unwrap_or(GlobalTransform::IDENTITY);
        let want = contact_shadows_from_effective(
            eff,
            &settings,
            &runtime,
            &tf,
            clip_from_view,
            cached_inv,
        );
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
                commands.entity(entity).remove::<ContactShadowsSettings>();
            }
            (None, None) => {}
        }
    }
}

/// Registers the screen-space contact shadows post-process (`#313`).
#[derive(Debug, Default, Clone, Copy)]
pub struct ContactShadowsPlugin;

impl Plugin for ContactShadowsPlugin {
    fn build(&self, app: &mut App) {
        if let Some(mut shaders) = app.world_mut().get_resource_mut::<Assets<Shader>>() {
            let shader = Shader::from_wesl(
                CONTACT_SHADOWS_SHADER_SOURCE,
                "embedded://etgold_client/contact_shadows.wesl",
            );
            let _ = shaders.insert(&CONTACT_SHADOWS_SHADER_HANDLE, shader);
        }
        app.add_plugins((
            ExtractComponentPlugin::<ContactShadowsSettings>::default(),
            UniformComponentPlugin::<ContactShadowsSettings>::default(),
        ))
        .add_systems(
            PostUpdate,
            sync_contact_shadows_system
                .after(bevy::transform::TransformSystems::Propagate)
                .after(bevy::camera::CameraUpdateSystems),
        );

        let Some(render_app) = app.get_sub_app_mut(RenderApp) else {
            return;
        };
        render_app
            .init_gpu_resource::<SpecializedRenderPipelines<ContactShadowsPipeline>>()
            .add_systems(RenderStartup, init_contact_shadows_pipeline)
            .add_systems(
                Render,
                prepare_contact_shadows_pipelines.in_set(RenderSystems::Prepare),
            )
            .add_systems(
                Core3d,
                contact_shadows_pass
                    .after(main_transparent_pass_3d)
                    .in_set(Core3dSystems::MainPass)
                    .before(Core3dSystems::EarlyPostProcess),
            );
    }
}

/// Render-world pipeline resources of the screen-space contact shadows pass.
#[derive(Resource)]
pub struct ContactShadowsPipeline {
    layout_single: BindGroupLayoutDescriptor,
    layout_multisampled: BindGroupLayoutDescriptor,
    sampler: Sampler,
    fullscreen_shader: FullscreenShader,
}

fn init_contact_shadows_pipeline(
    mut commands: Commands,
    render_device: Res<RenderDevice>,
    fullscreen_shader: Res<FullscreenShader>,
) {
    let layout_single = BindGroupLayoutDescriptor::new(
        "etgold_contact_shadows_layout",
        &BindGroupLayoutEntries::sequential(
            ShaderStages::FRAGMENT,
            (
                texture_2d(TextureSampleType::Float { filterable: true }),
                sampler(SamplerBindingType::Filtering),
                texture_depth_2d(),
                uniform_buffer::<ContactShadowsSettings>(true),
                uniform_buffer::<ViewUniform>(true),
            ),
        ),
    );
    let layout_multisampled = BindGroupLayoutDescriptor::new(
        "etgold_contact_shadows_layout_ms",
        &BindGroupLayoutEntries::sequential(
            ShaderStages::FRAGMENT,
            (
                texture_2d(TextureSampleType::Float { filterable: true }),
                sampler(SamplerBindingType::Filtering),
                texture_depth_2d_multisampled(),
                uniform_buffer::<ContactShadowsSettings>(true),
                uniform_buffer::<ViewUniform>(true),
            ),
        ),
    );
    let sampler = render_device.create_sampler(&SamplerDescriptor {
        mag_filter: FilterMode::Linear,
        min_filter: FilterMode::Linear,
        ..default()
    });
    commands.insert_resource(ContactShadowsPipeline {
        layout_single,
        layout_multisampled,
        sampler,
        fullscreen_shader: fullscreen_shader.clone(),
    });
}

/// Pipeline specialization key for [`ContactShadowsPipeline`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ContactShadowsPipelineKey {
    /// Target color format (`Rgba16Float` in HDR, swapchain sRGB in SDR).
    pub format: TextureFormat,
    /// `true` when the view's depth prepass texture is multisampled (`Msaa::samples() > 1`).
    pub multisampled: bool,
}

impl SpecializedRenderPipeline for ContactShadowsPipeline {
    type Key = ContactShadowsPipelineKey;

    fn specialize(&self, key: Self::Key) -> RenderPipelineDescriptor {
        RenderPipelineDescriptor {
            label: Some("etgold_contact_shadows".into()),
            layout: vec![if key.multisampled {
                self.layout_multisampled.clone()
            } else {
                self.layout_single.clone()
            }],
            vertex: self.fullscreen_shader.to_vertex_state(),
            fragment: Some(FragmentState {
                shader: CONTACT_SHADOWS_SHADER_HANDLE,
                shader_defs: if key.multisampled {
                    vec!["MULTISAMPLED".into()]
                } else {
                    Vec::new()
                },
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

/// Per-view specialized contact shadows pipeline (`bool` = multisampled depth prepass).
#[derive(Component)]
pub struct ViewContactShadowsPipeline(CachedRenderPipelineId, bool);

fn prepare_contact_shadows_pipelines(
    mut commands: Commands,
    pipeline_cache: Res<PipelineCache>,
    mut pipelines: ResMut<SpecializedRenderPipelines<ContactShadowsPipeline>>,
    pipeline: Res<ContactShadowsPipeline>,
    views: Query<(Entity, &ExtractedView, &Msaa), With<ContactShadowsSettings>>,
) {
    for (entity, view, msaa) in &views {
        let multisampled = msaa.samples() > 1;
        let id = pipelines.specialize(
            &pipeline_cache,
            &pipeline,
            ContactShadowsPipelineKey {
                format: view.target_format,
                multisampled,
            },
        );
        commands
            .entity(entity)
            .insert(ViewContactShadowsPipeline(id, multisampled));
    }
}

#[allow(clippy::type_complexity)]
fn contact_shadows_pass(
    view: ViewQuery<
        (
            &ViewTarget,
            &ViewPrepassTextures,
            &ViewContactShadowsPipeline,
            &DynamicUniformIndex<ContactShadowsSettings>,
            &ViewUniformOffset,
        ),
        With<ContactShadowsSettings>,
    >,
    shadow_pipeline: Res<ContactShadowsPipeline>,
    pipeline_cache: Res<PipelineCache>,
    uniforms: Res<ComponentUniforms<ContactShadowsSettings>>,
    view_uniforms: Res<ViewUniforms>,
    mut ctx: RenderContext,
    mut cached: Local<
        Option<(
            BufferId,
            BufferId,
            TextureViewId,
            TextureViewId,
            bool,
            BindGroup,
        )>,
    >,
) {
    let (target, prepass, view_pipeline, uniform_index, view_uniform_offset) = view.into_inner();
    let Some(depth_view) = prepass.depth_only_view() else {
        return;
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
    let Some(view_buffer) = view_uniforms.uniforms.buffer() else {
        return;
    };
    let Some(view_binding) = view_uniforms.uniforms.binding() else {
        return;
    };
    let buffer_id = buffer.id();
    let view_buffer_id = view_buffer.id();
    let multisampled = view_pipeline.1;
    let layout = if multisampled {
        &shadow_pipeline.layout_multisampled
    } else {
        &shadow_pipeline.layout_single
    };

    let post = target.post_process_write();
    let bind_group = match &mut *cached {
        Some((b, vb, src, depth, ms, bg))
            if *b == buffer_id
                && *vb == view_buffer_id
                && *src == post.source.id()
                && *depth == depth_view.id()
                && *ms == multisampled =>
        {
            bg
        }
        slot => {
            let bg = ctx.render_device().create_bind_group(
                "etgold_contact_shadows_bind_group",
                &pipeline_cache.get_bind_group_layout(layout),
                &BindGroupEntries::sequential((
                    post.source,
                    &shadow_pipeline.sampler,
                    depth_view,
                    uniform_binding,
                    view_binding,
                )),
            );
            &mut slot
                .insert((
                    buffer_id,
                    view_buffer_id,
                    post.source.id(),
                    depth_view.id(),
                    multisampled,
                    bg,
                ))
                .5
        }
    };

    let pass_descriptor = RenderPassDescriptor {
        label: Some("etgold_contact_shadows"),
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
    pass.set_bind_group(
        0,
        bind_group,
        &[uniform_index.index(), view_uniform_offset.offset],
    );
    pass.draw(0..3, 0..1);
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_2;

    use super::*;
    use crate::render::presets::VisualPreset;

    fn contact_shadows_app() -> (App, Entity) {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
            .init_resource::<LoadedMapAssets>()
            .insert_resource(VisualLabRuntimeAssets {
                has_sun: true,
                sun_dir_bevy: Vec3::new(0.0, 0.6, -0.8).normalize(),
                ..Default::default()
            })
            .init_resource::<VisualLabConfig>()
            .add_plugins(ContactShadowsPlugin);
        let cam = app
            .world_mut()
            .spawn((Camera3d::default(), GlobalTransform::IDENTITY))
            .id();
        (app, cam)
    }

    #[test]
    fn contact_shadows_for_rotates_sun_into_view_space_and_respects_guards() {
        let cfg = VisualLabConfig {
            enabled: true,
            contact_shadows: true,
            ..Default::default()
        };
        let settings = RenderSettings::with_preset(VisualPreset::EtGold);
        let runtime = VisualLabRuntimeAssets {
            has_sun: true,
            sun_dir_bevy: Vec3::NEG_Z,
            ..Default::default()
        };
        let proj = Projection::default().get_clip_from_view();

        // Yaw +90 deg left: world -Z (sun) lies to the camera's +X (right).
        let cam_tf = GlobalTransform::from_rotation(Quat::from_rotation_y(FRAC_PI_2));
        let cs = contact_shadows_for(&cfg, &settings, Some("oasis"), &runtime, &cam_tf, proj)
            .expect("contact shadows active");
        let sun_view = cs.sun_dir_view_and_strength.truncate();
        assert!(
            (sun_view - Vec3::X).length() < 1e-5,
            "sun_view={sun_view:?}"
        );
        assert!(cs.sun_dir_view_and_strength.w > 0.0 && cs.sun_dir_view_and_strength.w <= 0.45);
        assert!(cs.bias_and_steps.y <= 10.0 && cs.bias_and_steps.y >= 1.0);
        assert!((cs.ray_params.w - CONTACT_SHADOW_VIEWMODEL_NEAR_DEPTH).abs() < 1e-6);
        assert!((cs.clip_from_view * cs.view_from_clip).abs_diff_eq(Mat4::IDENTITY, 1e-4));

        // Singular / non-finite projection is rejected cleanly (zero NaN/inf risk).
        assert!(
            contact_shadows_for(
                &cfg,
                &settings,
                Some("oasis"),
                &runtime,
                &cam_tf,
                Mat4::ZERO,
            )
            .is_none()
        );
    }

    #[test]
    fn contact_shadows_attaches_updates_and_auto_bypasses_cleanly() {
        let (mut app, cam) = contact_shadows_app();
        app.update();
        let initial = *app
            .world()
            .get::<ContactShadowsSettings>(cam)
            .expect("attached on sunlit shadowed camera");
        assert!(initial.sun_dir_view_and_strength.w > 0.0);

        // Rotating the camera updates the view-space sun direction live.
        app.world_mut()
            .entity_mut(cam)
            .insert(GlobalTransform::from_rotation(Quat::from_rotation_y(
                FRAC_PI_2,
            )));
        app.update();
        let rotated = *app.world().get::<ContactShadowsSettings>(cam).unwrap();
        assert_ne!(
            rotated.sun_dir_view_and_strength.truncate(),
            initial.sun_dir_view_and_strength.truncate()
        );

        // No q3map_sun -> auto-bypassed and removed.
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .has_sun = false;
        app.update();
        assert!(app.world().get::<ContactShadowsSettings>(cam).is_none());

        // Sun restored -> re-attached; r_shadowQuality 0 -> auto-bypassed.
        app.world_mut()
            .resource_mut::<VisualLabRuntimeAssets>()
            .has_sun = true;
        app.update();
        assert!(app.world().get::<ContactShadowsSettings>(cam).is_some());
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .shadow_quality = Some(0);
        app.update();
        assert!(app.world().get::<ContactShadowsSettings>(cam).is_none());

        // Shadows restored -> re-attached; Classic -> removed.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .overrides
            .shadow_quality = None;
        app.update();
        assert!(app.world().get::<ContactShadowsSettings>(cam).is_some());
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        assert!(app.world().get::<ContactShadowsSettings>(cam).is_none());

        // ET Gold keeps graduated contact shadows active even with `r_expEnabled = 0` (#13);
        // turning `r_expContactShadows` off removes `ContactShadowsSettings` cleanly.
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::EtGold);
        app.update();
        assert!(!app.world().resource::<VisualLabConfig>().enabled);
        assert!(app.world().get::<ContactShadowsSettings>(cam).is_some());
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .contact_shadows = false;
        app.update();
        assert!(app.world().get::<ContactShadowsSettings>(cam).is_none());
    }
}
