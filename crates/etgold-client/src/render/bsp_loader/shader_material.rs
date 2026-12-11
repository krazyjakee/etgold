//! Shader texture loading and [`Q3EnhancedMaterial`] construction shared by world batches,
//! models and runtime shader remaps.

use bevy::prelude::*;
use etgold_shader::{AlphaGen, MapSource, ShaderDef, ShaderStage};
use etgold_vfs::Vfs;
use image::RgbaImage;

use super::{ImageSink, TextureCache};
use crate::render::image_quality::TextureLoadFlags;
use crate::render::material::{
    MultiscaleLuma, Q3_FLAG_DEPTH_WRITE_OFF, Q3_FLAG_DEPTH_WRITE_ON, Q3_MAX_STAGE_LAYERS,
    Q3EnhancedMaterial, Q3MaterialAnimation, Q3MaterialAnimations, Q3MaterialBuildInputs,
    Q3PbrSidecarInputs, Q3StageAnimation, build_q3_enhanced_material_with_pbr,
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
                .load_diffuse_with_streaming(vfs, images, path, clamped, flags, true)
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
    /// Whether the loaded diffuse texture contains any pixel with `alpha < 255`.
    pub diffuse_has_alpha: Option<bool>,
    /// `animMap` frames (or single image) of the base stage.
    pub base_frames: Vec<Handle<Image>>,
    /// Frames of every composited extra stage layer.
    pub layer_frames: Vec<Vec<Handle<Image>>>,
    /// Drop-in / procedural normal map.
    pub normal: Option<Handle<Image>>,
    /// Drop-in / procedural metallic-roughness map.
    pub roughness: Option<Handle<Image>>,
    /// Optional cosmetic indirect ambient occlusion map (`_ao` or `_orm` R-channel).
    pub occlusion: Option<Handle<Image>>,
    /// `true` when an authored `_m` or `_orm` sidecar supplied the metallic channel.
    pub has_authored_metallic: bool,
    /// Visual Lab height map.
    pub height: Option<Handle<Image>>,
    /// Procedural PBR maps were skipped because Bevy draws the surface unlit.
    pub pbr_skipped_unlit: bool,
}

/// Loads (or generates) every texture `def` needs into `texture_cache` / `images` without
/// building a material: used directly by map-load workers to decode off the main thread, and
/// by [`build_shader_material`].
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

    let allow_streaming = !dynamic_model || texture_cache.static_model_streaming();
    let (diffuse, diffuse_rgba) = texture_cache.load_diffuse_with_streaming(
        vfs,
        images,
        diffuse_path,
        clamped,
        flags,
        allow_streaming,
    );
    let diffuse_dims = diffuse_rgba
        .as_deref()
        .map(RgbaImage::dimensions)
        .or_else(|| texture_cache.cached_diffuse_dims(diffuse_path, clamped, flags));
    let diffuse_has_alpha = texture_cache.cached_diffuse_has_alpha(diffuse_path, clamped, flags);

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
    let (normal, roughness, occlusion, has_authored_metallic, height) =
        if wants_pbr && !pbr_skipped_unlit {
            // POM height maps are only loaded while POM is effectively on: with Visual Lab / POM off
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
            // Multi-stage `tcGen environment` coat shaders (e.g. `textures/radar/road_puddle1`,
            // `road_bigpuddle`, `metal_wet1`) bind the blurry sky envmap in Stage 0 and the real
            // surface texture in a later stage. Derive procedural normal/roughness/AO/height maps
            // from `primary_material_texture` so puddle/wet brushes keep the asphalt/metal grain
            // of neighbouring brushes instead of turning mirror-flat from `envmap_radar.tga`.
            let pbr_source_path = def.primary_material_texture().unwrap_or(diffuse_path);
            // On a diffuse cache hit, decode the source once for every missing PBR map.
            let shared_pyramid = match diffuse_rgba.as_deref() {
                Some(rgba) if pbr_source_path == diffuse_path => {
                    let max_dim = texture_cache.procedural_pbr_max_dim();
                    Some(MultiscaleLuma::from_diffuse_capped(rgba, max_dim))
                }
                _ if texture_cache.pbr_maps_missing(
                    pbr_source_path,
                    base_roughness,
                    metallic,
                    material_class,
                    want_height,
                ) =>
                {
                    texture_cache.decode_pbr_pyramid(vfs, pbr_source_path)
                }
                _ => None,
            };
            let n = texture_cache.load_or_generate_normal(
                vfs,
                images,
                pbr_source_path,
                shared_pyramid.as_ref(),
                material_class,
                want_height,
            );
            let (r, has_m) = match texture_cache.load_or_generate_roughness(
                vfs,
                images,
                pbr_source_path,
                shared_pyramid.as_ref(),
                base_roughness,
                metallic,
                material_class,
            ) {
                Some((handle, has_m)) => (Some(handle), has_m),
                None => (None, false),
            };
            let ao = texture_cache.load_occlusion_sidecar(images, pbr_source_path);
            let h = if want_height {
                texture_cache.load_or_generate_height(
                    vfs,
                    images,
                    pbr_source_path,
                    shared_pyramid.as_ref(),
                )
            } else {
                None
            };
            (n, r, ao, has_m, h)
        } else {
            (None, None, None, false, None)
        };

    ShaderTextures {
        diffuse,
        diffuse_dims,
        diffuse_has_alpha,
        base_frames,
        layer_frames,
        normal,
        roughness,
        occlusion,
        has_authored_metallic,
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

    let mut mat = build_q3_enhanced_material_with_pbr(
        Q3MaterialBuildInputs {
            shader: def,
            diffuse_texture: textures.diffuse,
            normal_texture: textures.normal,
            roughness_texture: textures.roughness,
            height_texture: textures.height,
            diffuse_dims: textures.diffuse_dims,
            has_lightmap,
            settings,
            layer_textures,
        },
        Q3PbrSidecarInputs {
            occlusion_texture: textures.occlusion,
            has_authored_metallic_map: textures.has_authored_metallic,
        },
    );
    // Single-stage dynamic model shaders authored with `blendFunc GL_SRC_ALPHA
    // GL_ONE_MINUS_SRC_ALPHA` on a fully opaque RGB texture (e.g. `zz_etgold_xmas_v3` hats)
    // evaluate to 100% opaque colour, but leaving them in `AlphaMode::Blend` disables depth
    // writes and lets back-facing interior triangles sort over the front. Promote them to
    // opaque with depth writes restored when no alpha source can ever produce `< 1.0`.
    let opaque_blend_model = dynamic_model
        && mat.base.alpha_mode == AlphaMode::Blend
        && textures.diffuse_has_alpha == Some(false)
        && mat.base.base_color.alpha() >= 0.999
        && !def.polygon_offset
        && !def.pbr_hint.is_water
        && !def.pbr_hint.is_glass
        && !is_fog_only_shader(def)
        && plan.layers.is_empty()
        && plan
            .base
            .is_some_and(|st| st.alpha_gen == AlphaGen::Identity && st.alpha_func.is_none());
    if opaque_blend_model {
        mat.base.alpha_mode = AlphaMode::Opaque;
        mat.extension.params.flags &= !(Q3_FLAG_DEPTH_WRITE_OFF | Q3_FLAG_DEPTH_WRITE_ON);
    }
    if textures.pbr_skipped_unlit {
        // Keep the scalars the (never sampled) procedural maps implied, so prepass / deferred
        // outputs stay bit-identical.
        let (roughness, metallic) =
            standard_pbr_scalars(def, settings, true, textures.has_authored_metallic);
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
