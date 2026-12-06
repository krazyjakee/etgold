//! Shared helpers for fullscreen post-process passes (`Core3d`).

use bevy::core_pipeline::FullscreenShader;
use bevy::prelude::*;
use bevy::render::extract_component::{ComponentUniforms, DynamicUniformIndex};
use bevy::render::render_resource::binding_types::{sampler, texture_2d, uniform_buffer};
use bevy::render::render_resource::{
    BindGroup, BindGroupEntries, BindGroupLayoutDescriptor, BindGroupLayoutEntries, BufferId,
    CachedRenderPipelineId, ColorTargetState, ColorWrites, FragmentState, Operations,
    PipelineCache, RenderPassColorAttachment, RenderPassDescriptor, RenderPipeline,
    RenderPipelineDescriptor, Sampler, SamplerBindingType, ShaderStages, ShaderType, TextureFormat,
    TextureSampleType, TextureView, TextureViewId,
};
use bevy::render::renderer::RenderContext;
use bevy::render::view::ViewTarget;

/// Records a single fullscreen triangle render pass (`draw(0..3, 0..1)`) targeting `destination`.
pub(crate) fn draw_fullscreen_post_pass(
    ctx: &mut RenderContext,
    label: &'static str,
    destination: &TextureView,
    pipeline: &RenderPipeline,
    bind_group: &BindGroup,
    dynamic_offsets: &[u32],
) {
    let pass_descriptor = RenderPassDescriptor {
        label: Some(label),
        color_attachments: &[Some(RenderPassColorAttachment {
            view: destination,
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
    pass.set_bind_group(0, bind_group, dynamic_offsets);
    pass.draw(0..3, 0..1);
}

/// Standard `(source_texture, filtering_sampler, dynamic_uniform_buffer<T>)` fragment layout used
/// by single-input fullscreen post-process passes.
pub(crate) fn simple_post_layout<T: ShaderType>(label: &'static str) -> BindGroupLayoutDescriptor {
    BindGroupLayoutDescriptor::new(
        label,
        &BindGroupLayoutEntries::sequential(
            ShaderStages::FRAGMENT,
            (
                texture_2d(TextureSampleType::Float { filterable: true }),
                sampler(SamplerBindingType::Filtering),
                uniform_buffer::<T>(true),
            ),
        ),
    )
}

/// Standard fullscreen triangle [`RenderPipelineDescriptor`] writing all color channels to `format`.
pub(crate) fn simple_post_pipeline_descriptor(
    label: &'static str,
    layout: BindGroupLayoutDescriptor,
    fullscreen_shader: &FullscreenShader,
    fragment_shader: Handle<Shader>,
    format: TextureFormat,
) -> RenderPipelineDescriptor {
    RenderPipelineDescriptor {
        label: Some(label.into()),
        layout: vec![layout],
        vertex: fullscreen_shader.to_vertex_state(),
        fragment: Some(FragmentState {
            shader: fragment_shader,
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

/// Cached bind group for a single-input fullscreen post-process pass.
pub(crate) type SimplePostBindGroupCache = Option<(BufferId, TextureViewId, BindGroup)>;

/// Executes a single-input fullscreen post-process pass against `target.post_process_write()`,
/// reusing `cached` whenever the uniform buffer and source view IDs are unchanged.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_simple_post_pass<T: Component + ShaderType>(
    ctx: &mut RenderContext,
    target: &ViewTarget,
    pipeline_id: CachedRenderPipelineId,
    uniform_index: &DynamicUniformIndex<T>,
    layout: &BindGroupLayoutDescriptor,
    sampler: &Sampler,
    pipeline_cache: &PipelineCache,
    uniforms: &ComponentUniforms<T>,
    cached: &mut SimplePostBindGroupCache,
    bind_group_label: &'static str,
    pass_label: &'static str,
) {
    let Some(pipeline) = pipeline_cache.get_render_pipeline(pipeline_id) else {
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
    let bind_group = match cached {
        Some((b, t, bg)) if *b == buffer_id && *t == post.source.id() => bg,
        slot => {
            let bg = ctx.render_device().create_bind_group(
                bind_group_label,
                &pipeline_cache.get_bind_group_layout(layout),
                &BindGroupEntries::sequential((post.source, sampler, uniform_binding)),
            );
            &mut slot.insert((buffer_id, post.source.id(), bg)).2
        }
    };

    draw_fullscreen_post_pass(
        ctx,
        pass_label,
        post.destination,
        pipeline,
        bind_group,
        &[uniform_index.index()],
    );
}
