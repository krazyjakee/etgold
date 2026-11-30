//! Shader texture loading (`load_shader_textures`) and `Q3EnhancedMaterial` construction
//! (`build_shader_material`, `build_model_shader_material`) shared by world batches, models,
//! and runtime shader remaps.

use bevy::prelude::*;
use etgold_shader::{MapSource, ShaderDef, ShaderStage};
use etgold_vfs::Vfs;
use image::RgbaImage;

use super::texture_cache::{ImageSink, TextureCache};
use crate::render::image_quality::TextureLoadFlags;
use crate::render::material::{
    MultiscaleLuma, Q3_MAX_STAGE_LAYERS, Q3EnhancedMaterial, Q3MaterialAnimation,
    Q3MaterialAnimations, Q3MaterialBuildInputs, Q3StageAnimation, build_q3_enhanced_material,
    compute_exp_meta_flags, is_fog_only_shader, material_is_unlit, plan_stage_layers,
    primary_diffuse_stage, stage_texture_frames, standard_pbr_scalars,
};
use crate::render::presets::RenderSettings;

/// Loads every texture frame of `stage` (all `animMap` frames, or its single image).
fn load_stage_frames<S: ImageSink + ?Sized>(
    texture_cache: &mut TextureCache,
    vfs: &Vfs,
    images: &mut S,
    stage: &ShaderStage,
    flags: TextureLoadFlags,
) -> Vec<Handle<Image>> {
    let clamped = matches!(stage.map, Some(MapSource::ClampMap(_)));
    stage_texture_frames(stage)
        .into_iter()
        .map(|path| {
            texture_cache
                .load_diffuse_with(vfs, images, path, clamped, flags)
                .0
        })
        .collect()
}

/// Every texture of one shader material, loaded through [`TextureCache`].
pub struct ShaderTextures {
    /// Primary diffuse texture (checkerboard when missing).
    pub diffuse: Handle<Image>,
    /// Source dimensions of the diffuse texture, if known.
    pub diffuse_dims: Option<(u32, u32)>,
    /// `animMap` frames (or single image) of the base stage.
    pub base_frames: Vec<Handle<Image>>,
    /// Frames of every composited extra stage layer.
    pub layer_frames: Vec<Vec<Handle<Image>>>,
    /// Drop-in / procedural normal map.
    pub normal: Option<Handle<Image>>,
    /// Drop-in / procedural metallic-roughness map.
    pub roughness: Option<Handle<Image>>,
    /// Visual Lab height map.
    pub height: Option<Handle<Image>>,
    /// Procedural PBR maps were skipped because Bevy draws the surface unlit.
    pub pbr_skipped_unlit: bool,
}

/// Loads (or generates) every texture `def` needs into `texture_cache` / `images` without
/// building a material: used directly by map-load workers to decode off the main thread
///, and by [`build_shader_material`].
///
/// `dynamic_model` keeps procedural PBR maps on surfaces that are unlit at build time, since
/// model spawners may switch those materials to lit afterwards.
#[allow(clippy::too_many_arguments)]
pub fn load_shader_textures<S: ImageSink + ?Sized>(
    def: &ShaderDef,
    has_lightmap: bool,
    dynamic_model: bool,
    vfs: &Vfs,
    settings: &RenderSettings,
    texture_cache: &mut TextureCache,
    images: &mut S,
) -> ShaderTextures {
    let profile = settings.profile();
    let flags = TextureLoadFlags::for_shader(def);
    let diffuse_path = def.primary_diffuse_texture().unwrap_or(def.name.as_str());
    let clamped =
        primary_diffuse_stage(def).is_some_and(|st| matches!(st.map, Some(MapSource::ClampMap(_))));

    let (diffuse, diffuse_rgba) =
        texture_cache.load_diffuse_with(vfs, images, diffuse_path, clamped, flags);
    let diffuse_dims = diffuse_rgba
        .as_deref()
        .map(RgbaImage::dimensions)
        .or_else(|| texture_cache.cached_diffuse_dims(diffuse_path, clamped, flags));

    // Multi-stage composition: load every animMap frame of the base stage and the
    // textures of up to Q3_MAX_STAGE_LAYERS extra stages.
    let plan = plan_stage_layers(def);
    let base_frames = plan.base.map_or_else(Vec::new, |stage| {
        load_stage_frames(texture_cache, vfs, images, stage, flags)
    });
    let layer_frames = plan
        .layers
        .iter()
        .map(|stage| load_stage_frames(texture_cache, vfs, images, stage, flags))
        .collect();

    // Bevy never samples normal / metallic-roughness maps of unlit or fog-only materials.
    let wants_pbr =
        profile.procedural_normals && !def.pbr_hint.is_water && !is_fog_only_shader(def);
    let pbr_skipped_unlit = wants_pbr && !dynamic_model && material_is_unlit(def, has_lightmap);
    let (normal, roughness, height) = if wants_pbr && !pbr_skipped_unlit {
        // POM height maps only while POM is effectively on: with Visual Lab / POM off
        // eligible materials are remembered and get their height map lazily on toggle-on.
        let want_height = texture_cache.pom_heights()
            && !dynamic_model
            && (compute_exp_meta_flags(def, has_lightmap, diffuse_dims)
                & crate::render::material::Q3_META_ALLOW_POM)
                != 0;
        let (base_roughness, metallic, material_class) = (
            def.pbr_hint.roughness,
            def.pbr_hint.metallic,
            def.pbr_hint.material_class,
        );
        // On a diffuse cache hit, decode the source once for every missing PBR map.
        let shared_source;
        let source = match diffuse_rgba.as_deref() {
            Some(rgba) => Some(rgba),
            None if texture_cache.pbr_maps_missing_for_class(
                diffuse_path,
                base_roughness,
                metallic,
                material_class,
                want_height,
            ) =>
            {
                shared_source = texture_cache.decode_pbr_source(vfs, diffuse_path);
                shared_source.as_ref()
            }
            None => None,
        };
        let mut luma_pyramid: Option<MultiscaleLuma> = None;
        let n = texture_cache.load_or_generate_normal_with_pyramid(
            vfs,
            images,
            diffuse_path,
            source,
            material_class,
            want_height,
            &mut luma_pyramid,
        );
        let r = texture_cache.load_or_generate_roughness_with_pyramid(
            vfs,
            images,
            diffuse_path,
            source,
            base_roughness,
            metallic,
            material_class,
            &mut luma_pyramid,
        );
        let h = if want_height {
            texture_cache.load_or_generate_height_with_pyramid(
                vfs,
                images,
                diffuse_path,
                source,
                &mut luma_pyramid,
            )
        } else {
            None
        };
        (n, r, h)
    } else {
        (None, None, None)
    };

    ShaderTextures {
        diffuse,
        diffuse_dims,
        base_frames,
        layer_frames,
        normal,
        roughness,
        height,
        pbr_skipped_unlit,
    }
}

/// Builds one [`Q3EnhancedMaterial`] for `def` (all stage textures with `nopicmip` /
/// `nomipmaps` honoured, `animMap` frames, procedural PBR maps) and registers its animation.
///
/// Shared by the BSP loader and runtime shader remaps.
#[allow(clippy::too_many_arguments)]
pub fn build_shader_material(
    def: &ShaderDef,
    has_lightmap: bool,
    vfs: &Vfs,
    settings: &RenderSettings,
    texture_cache: &mut TextureCache,
    images: &mut Assets<Image>,
    materials: &mut Assets<Q3EnhancedMaterial>,
    animations: &mut Q3MaterialAnimations,
) -> Handle<Q3EnhancedMaterial> {
    build_shader_material_for(
        def,
        has_lightmap,
        false,
        vfs,
        settings,
        texture_cache,
        images,
        materials,
        animations,
    )
}

/// [`build_shader_material`] for dynamic model surfaces, whose lit state may change after the
/// build (procedural PBR maps are kept on build-time unlit surfaces).
#[allow(clippy::too_many_arguments)]
pub fn build_model_shader_material(
    def: &ShaderDef,
    vfs: &Vfs,
    settings: &RenderSettings,
    texture_cache: &mut TextureCache,
    images: &mut Assets<Image>,
    materials: &mut Assets<Q3EnhancedMaterial>,
    animations: &mut Q3MaterialAnimations,
) -> Handle<Q3EnhancedMaterial> {
    build_shader_material_for(
        def,
        false,
        true,
        vfs,
        settings,
        texture_cache,
        images,
        materials,
        animations,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_shader_material_for(
    def: &ShaderDef,
    has_lightmap: bool,
    dynamic_model: bool,
    vfs: &Vfs,
    settings: &RenderSettings,
    texture_cache: &mut TextureCache,
    images: &mut Assets<Image>,
    materials: &mut Assets<Q3EnhancedMaterial>,
    animations: &mut Q3MaterialAnimations,
) -> Handle<Q3EnhancedMaterial> {
    let textures = load_shader_textures(
        def,
        has_lightmap,
        dynamic_model,
        vfs,
        settings,
        texture_cache,
        images,
    );
    let plan = plan_stage_layers(def);
    let base_animation = plan.base.map_or_else(Q3StageAnimation::default, |stage| {
        Q3StageAnimation::new(stage, textures.base_frames)
    });
    let mut layer_textures: [Option<Handle<Image>>; Q3_MAX_STAGE_LAYERS] = Default::default();
    let mut layer_animations = Vec::with_capacity(plan.layers.len());
    for ((slot, stage), frames) in layer_textures
        .iter_mut()
        .zip(plan.layers.iter())
        .zip(textures.layer_frames)
    {
        *slot = frames.first().cloned();
        layer_animations.push(Q3StageAnimation::new(stage, frames));
    }
    if plan.dropped > 0 {
        tracing::debug!(
            shader = %def.name,
            dropped = plan.dropped,
            "shader has more visible stages than Q3EnhancedMaterial composites"
        );
    }

    let mut mat = build_q3_enhanced_material(Q3MaterialBuildInputs {
        shader: def,
        diffuse_texture: textures.diffuse,
        normal_texture: textures.normal,
        roughness_texture: textures.roughness,
        height_texture: textures.height,
        diffuse_dims: textures.diffuse_dims,
        has_lightmap,
        settings,
        layer_textures,
    });
    if textures.pbr_skipped_unlit {
        // Keep the scalars the (never sampled) procedural maps implied, so prepass / deferred
        // outputs stay bit-identical.
        let (roughness, metallic) = standard_pbr_scalars(def, has_lightmap, settings, true);
        mat.base.perceptual_roughness = roughness;
        mat.base.metallic = metallic;
    }
    // POM-eligible but built without a height map (POM off): remember it for lazy generation.
    let pom_source = (!dynamic_model
        && mat.extension.height_texture.is_none()
        && settings.profile().procedural_normals
        && !textures.pbr_skipped_unlit
        && !def.pbr_hint.is_water
        && !is_fog_only_shader(def)
        && (mat.extension.params.exp_info.z & crate::render::material::Q3_META_ALLOW_POM) != 0)
        .then(|| {
            def.primary_diffuse_texture()
                .unwrap_or(def.name.as_str())
                .to_owned()
        });
    let handle = materials.add(mat);
    if let Some(path) = pom_source {
        texture_cache.note_pom_height_source(handle.id(), &path);
    }
    animations.register(
        &handle,
        Q3MaterialAnimation {
            base: base_animation,
            layers: layer_animations,
        },
    );
    handle
}
