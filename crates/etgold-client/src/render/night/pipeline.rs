//! Render-world side of the night post-process pass: pipeline layouts and specialization,
//! MSAA-aware depth binding and the `Core3d` pass node.

use bevy::core_pipeline::FullscreenShader;
use bevy::render::extract_component::{
    ComponentUniforms, DynamicUniformIndex,
};
use bevy::render::render_asset::RenderAssets;
use bevy::render::render_resource::binding_types::{
    sampler, texture_2d, texture_depth_2d, texture_depth_2d_multisampled, uniform_buffer,
};
use bevy::render::render_resource::{
    BindGroup, BindGroupEntries, BindGroupLayoutDescriptor, BindGroupLayoutEntries, BufferId,
    CachedRenderPipelineId, ColorTargetState, ColorWrites, FilterMode, FragmentState,
    Operations, PipelineCache, RenderPassColorAttachment, RenderPassDescriptor,
    RenderPipelineDescriptor, Sampler, SamplerBindingType, SamplerDescriptor, ShaderStages,
    SpecializedRenderPipeline, SpecializedRenderPipelines, TextureFormat, TextureSampleType,
    TextureUsages, TextureViewId,
};
use bevy::render::renderer::{RenderContext, RenderDevice, ViewQuery};
use bevy::render::texture::{FallbackImage, GpuImage};
use bevy::render::view::{
    ExtractedView, Msaa, ViewDepthStencilTexture, ViewTarget,
};

use super::*;

/// Render-world pipeline resources of the night lighting pass.
#[derive(Resource)]
pub struct NightLightingPipeline {
    /// Layout with a single-sample scene depth texture.
    layout: BindGroupLayoutDescriptor,
    /// Layout with a multisampled (MSAA) scene depth texture.
    layout_msaa: BindGroupLayoutDescriptor,
    sampler: Sampler,
    fullscreen_shader: FullscreenShader,
}

pub(super) fn init_night_lighting_pipeline(
    mut commands: Commands,
    render_device: Res<RenderDevice>,
    fullscreen_shader: Res<FullscreenShader>,
) {
    let layout = BindGroupLayoutDescriptor::new(
        "etgold_night_lighting_layout",
        &BindGroupLayoutEntries::sequential(
            ShaderStages::FRAGMENT,
            (
                texture_2d(TextureSampleType::Float { filterable: true }),
                sampler(SamplerBindingType::Filtering),
                uniform_buffer::<NightLightingPost>(true),
                texture_depth_2d(),
                // Night sky-shelter map (`Rg32Float`, read with `textureLoad`).
                texture_2d(TextureSampleType::Float { filterable: false }),
            ),
        ),
    );
    let layout_msaa = BindGroupLayoutDescriptor::new(
        "etgold_night_lighting_layout_msaa",
        &BindGroupLayoutEntries::sequential(
            ShaderStages::FRAGMENT,
            (
                texture_2d(TextureSampleType::Float { filterable: true }),
                sampler(SamplerBindingType::Filtering),
                uniform_buffer::<NightLightingPost>(true),
                texture_depth_2d_multisampled(),
                texture_2d(TextureSampleType::Float { filterable: false }),
            ),
        ),
    );
    let sampler = render_device.create_sampler(&SamplerDescriptor {
        mag_filter: FilterMode::Nearest,
        min_filter: FilterMode::Nearest,
        ..default()
    });
    commands.insert_resource(NightLightingPipeline {
        layout,
        layout_msaa,
        sampler,
        fullscreen_shader: fullscreen_shader.clone(),
    });
}

/// Night lighting pipeline key: view target format and whether the scene depth is multisampled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct NightLightingPipelineKey {
    format: TextureFormat,
    multisampled: bool,
}

impl SpecializedRenderPipeline for NightLightingPipeline {
    type Key = NightLightingPipelineKey;

    fn specialize(&self, key: Self::Key) -> RenderPipelineDescriptor {
        let (layout, shader_defs) = if key.multisampled {
            (self.layout_msaa.clone(), vec!["MULTISAMPLED".into()])
        } else {
            (self.layout.clone(), Vec::new())
        };
        RenderPipelineDescriptor {
            label: Some("etgold_night_lighting".into()),
            layout: vec![layout],
            vertex: self.fullscreen_shader.to_vertex_state(),
            fragment: Some(FragmentState {
                shader: NIGHT_LIGHTING_SHADER_HANDLE,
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

/// Per-view specialized night lighting pipeline (and whether it expects MSAA depth).
#[derive(Component)]
pub struct ViewNightLightingPipeline(CachedRenderPipelineId, bool);

/// The night pass reads the main depth texture so lamp haze stops at the first opaque surface:
/// request `TEXTURE_BINDING` on night-lit cameras (like Bevy's depth of field).
pub(super) fn configure_night_lighting_depth_usage(
    mut cameras: Query<&mut Camera3d, With<NightLightingPost>>,
) {
    for mut camera_3d in &mut cameras {
        let mut usages = TextureUsages::from(camera_3d.depth_texture_usages);
        if !usages.contains(TextureUsages::TEXTURE_BINDING) {
            usages |= TextureUsages::TEXTURE_BINDING;
            camera_3d.depth_texture_usages = usages.into();
        }
    }
}

pub(super) fn prepare_night_lighting_pipelines(
    mut commands: Commands,
    pipeline_cache: Res<PipelineCache>,
    mut pipelines: ResMut<SpecializedRenderPipelines<NightLightingPipeline>>,
    pipeline: Res<NightLightingPipeline>,
    views: Query<(Entity, &ExtractedView, Option<&Msaa>), With<NightLightingPost>>,
) {
    for (entity, view, msaa) in &views {
        let multisampled = msaa.is_some_and(|m| *m != Msaa::Off);
        let key = NightLightingPipelineKey {
            format: view.target_format,
            multisampled,
        };
        let id = pipelines.specialize(&pipeline_cache, &pipeline, key);
        commands
            .entity(entity)
            .insert(ViewNightLightingPipeline(id, multisampled));
    }
}

#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub(in crate::render) fn night_lighting_pass(
    view: ViewQuery<
        (
            &ViewTarget,
            &ViewDepthStencilTexture,
            &ViewNightLightingPipeline,
            &DynamicUniformIndex<NightLightingPost>,
        ),
        With<NightLightingPost>,
    >,
    night_pipeline: Res<NightLightingPipeline>,
    pipeline_cache: Res<PipelineCache>,
    uniforms: Res<ComponentUniforms<NightLightingPost>>,
    shelter: Option<Res<NightShelterMap>>,
    gpu_images: Res<RenderAssets<GpuImage>>,
    fallback_image: Res<FallbackImage>,
    mut ctx: RenderContext,
    mut cached: Local<
        Option<(
            BufferId,
            TextureViewId,
            TextureViewId,
            TextureViewId,
            BindGroup,
        )>,
    >,
) {
    let (target, depth, view_pipeline, uniform_index) = view.into_inner();
    // The depth texture must be sampleable and match the specialized MSAA variant; otherwise skip
    // the pass this frame (e.g. the frame before `TEXTURE_BINDING` takes effect).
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
        &night_pipeline.layout_msaa
    } else {
        &night_pipeline.layout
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
    // Without roof data (or before its upload) the uniform's zero bounds keep the shader from
    // reading the placeholder texture.
    let shelter_view = shelter
        .as_deref()
        .and_then(|s| s.image.as_ref())
        .and_then(|handle| gpu_images.get(handle))
        .map_or(&fallback_image.d2.texture_view, |gpu| &gpu.texture_view);

    let post = target.post_process_write();
    let bind_group = match &mut *cached {
        Some((b, t, d, s, bg))
            if *b == buffer_id
                && *t == post.source.id()
                && *d == depth_view.id()
                && *s == shelter_view.id() =>
        {
            bg
        }
        slot => {
            let bg = ctx.render_device().create_bind_group(
                "etgold_night_lighting_bind_group",
                &pipeline_cache.get_bind_group_layout(layout),
                &BindGroupEntries::sequential((
                    post.source,
                    &night_pipeline.sampler,
                    uniform_binding,
                    depth_view,
                    shelter_view,
                )),
            );
            &mut slot
                .insert((
                    buffer_id,
                    post.source.id(),
                    depth_view.id(),
                    shelter_view.id(),
                    bg,
                ))
                .4
        }
    };

    let pass_descriptor = RenderPassDescriptor {
        label: Some("etgold_night_lighting"),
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
