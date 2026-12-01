//! Render-world pass copying the camera's prepass depth into the filterable soft-particle
//! depth image (`#200`).

use bevy::core_pipeline::FullscreenShader;
use bevy::core_pipeline::prepass::ViewPrepassTextures;
use bevy::prelude::*;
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

use super::{SOFT_PARTICLE_DEPTH_SHADER_HANDLE, SoftParticleDepthSource};

/// Render-world depth-copy pipeline resources.
#[derive(Resource)]
pub struct SoftDepthCopyPipeline {
    layout_single: BindGroupLayoutDescriptor,
    layout_multisampled: BindGroupLayoutDescriptor,
    fullscreen_shader: FullscreenShader,
}

pub(super) fn init_soft_depth_copy_pipeline(
    mut commands: Commands,
    fullscreen_shader: Res<FullscreenShader>,
) {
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

pub(super) fn prepare_soft_depth_copy_pipelines(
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

pub(super) fn soft_depth_copy_pass(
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
