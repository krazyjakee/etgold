//! `Q3EnhancedMaterial` (`ExtendedMaterial<StandardMaterial, Q3EnhancedExtension>`),
//! automatic `PbrSurfaceHint` mapping, CPU procedural Sobel normal/roughness generation,
//! N-stage Q3/W:ET stage compositing (per-stage `blendFunc`, `rgbGen`/`alphaGen`, `tcGen
//! environment`, `animMap`), vertex-colour lighting selection, and per-frame animated shader
//! uniform updates.
//!
//! Stage model: the first visible (non-lightmap) stage is the *base* layer sampled by
//! `StandardMaterial`; up to [`Q3_MAX_STAGE_LAYERS`] following visible stages are composited in
//! `q3_enhanced.wgsl` with their own `blendFunc` (albedo layers), or added after lighting
//! (additive glow layers). `$lightmap` stages are realised by the Bevy [`bevy::pbr::Lightmap`]
//! or, on vertex-lit faces, by baked vertex lighting. The CPU reference of this composition is
//! [`etgold_shader::eval::composite_stages`].

use bevy::asset::{AssetId, uuid_handle};
use bevy::mesh::{MeshTag, MeshVertexBufferLayoutRef};
use bevy::pbr::{
    ExtendedMaterial, MaterialExtension, MaterialExtensionKey, MaterialExtensionPipeline,
    MeshPipelineKey,
};
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, ColorWrites, CompareFunction, Face, FragmentState, RenderPipelineDescriptor,
    ShaderType, SpecializedMeshPipelineError,
};
use bevy::shader::{ShaderDefVal, ShaderRef};
use std::collections::HashMap;
use std::sync::Arc;

use etgold_shader::eval::{
    blend_factor_code, evaluate_alpha_gen, evaluate_rgb_gen, has_autosprite,
};
use etgold_shader::{
    AlphaFunc, AlphaGen, BlendFactor, BlendFunc, CullMode, MapSource, RgbGen, ShaderDef,
    ShaderStage, SurfaceParms, TcGen, TcMod, WaveForm, WaveFunc,
};

use super::presets::{RenderSettings, VisualPreset};

mod textures;
pub(crate) use textures::MultiscaleLuma;
pub use textures::{
    clamped_linear_sampler, compose_metallic_roughness_sidecars, generate_multiscale_height_map,
    generate_multiscale_normal_and_height_map, generate_multiscale_normal_map,
    generate_procedural_normal_map, generate_procedural_roughness_map, procedural_normal_rgba,
    procedural_roughness_rgba, repeating_linear_sampler,
};

/// Stable UUID handle for the embedded `q3_enhanced.wgsl` WESL/WGSL material extension shader.
pub const Q3_ENHANCED_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001101");

/// Embedded shader source loaded as WESL so Bevy 0.20 resolves `bevy_pbr::*` imports regardless
/// of working directory.
pub const Q3_ENHANCED_SHADER_SOURCE: &str = include_str!("../../assets/shaders/q3_enhanced.wgsl");

/// Uniform flag: surface is reflective animated water (`surfaceparm water`).
pub const Q3_FLAG_IS_WATER: u32 = 1 << 0;
/// Uniform flag: surface is reflective glass (`surfaceparm glass`).
pub const Q3_FLAG_IS_GLASS: u32 = 1 << 1;
/// Uniform flag: surface emits light (`q3map_surfacelight`, lava, or additive glow).
pub const Q3_FLAG_IS_EMISSIVE: u32 = 1 << 2;
/// Uniform flag: stage uses periodic `rgbGen wave` modulation.
pub const Q3_FLAG_HAS_WAVE_RGB: u32 = 1 << 3;
/// Uniform flag: stage uses sinusoidal `tcMod turb` UV distortion.
pub const Q3_FLAG_HAS_TC_TURB: u32 = 1 << 4;
/// Uniform flag: surface mesh carries a baked BSP lightmap on `UV_1`.
pub const Q3_FLAG_HAS_LIGHTMAP: u32 = 1 << 5;
/// Uniform flag: vertex RGB carries baked lighting (ET `LIGHTMAP_BY_VERTEX` / `rgbGen vertex`).
pub const Q3_FLAG_VERTEX_LIGHT: u32 = 1 << 6;
/// Uniform flag: base albedo is tinted by vertex RGB (`rgbGen vertex` on a lightmapped surface).
pub const Q3_FLAG_VERTEX_TINT: u32 = 1 << 7;
/// Uniform flag: base alpha is modulated by vertex alpha (`alphaGen vertex`).
pub const Q3_FLAG_BASE_ALPHA_VERTEX: u32 = 1 << 8;
/// Uniform flag: base stage uses `tcGen environment`.
pub const Q3_FLAG_BASE_TCGEN_ENV: u32 = 1 << 9;
/// Uniform flag: surface is fullbright (rendered unlit, like an ET stage without lightmap).
pub const Q3_FLAG_FULLBRIGHT: u32 = 1 << 10;
/// Uniform flag: base alpha is modulated by `1 - vertex alpha` (`alphaGen oneMinusVertex`).
pub const Q3_FLAG_BASE_ALPHA_ONE_MINUS_VERTEX: u32 = 1 << 11;
/// Uniform flag: `distanceCull` foliage fade (`fade_params`, radix in `UV_1.x`).
pub const Q3_FLAG_DISTANCE_CULL: u32 = 1 << 12;
/// Uniform flag: first-stage `blendFunc GL_ZERO GL_ONE_MINUS_SRC_COLOR` (inverse filter, e.g.
/// fueldump `snow_track03` tyre tracks): the multiply blend receives `1 - src` (gamma space).
pub const Q3_FLAG_BASE_INVERT_FILTER: u32 = 1 << 13;
/// Uniform flag: multiplicative first-stage blend; texture alpha is ignored (forced to `1`).
pub const Q3_FLAG_BASE_OPAQUE_ALPHA: u32 = 1 << 14;
/// Uniform flag (Classic preset): baked light is applied as ET's exact gamma-space
/// `texture * light` and output directly (no Bevy PBR lighting).
pub const Q3_FLAG_ET_GAMMA_LIGHT: u32 = 1 << 15;
/// Uniform flag: surface receives baked light (lightmap or vertex light); lets preset changes
/// toggle [`Q3_FLAG_ET_GAMMA_LIGHT`] live.
pub const Q3_FLAG_BAKED_LIGHT: u32 = 1 << 16;
/// Uniform flag: base stage or at least one active extra layer uses `tcGen environment`.
pub const Q3_FLAG_NEEDS_ENV_UV: u32 = 1 << 17;
/// Uniform flag (#208): the camera renders SDR (Classic) with non-neutral `r_gamma` /
/// `r_intensity`, so the shader applies the camera `ColorGrading` itself (Bevy only grades in
/// the HDR tonemapping post pass). See [`RenderSettings::sdr_shader_grading`].
pub const Q3_FLAG_SDR_GRADING: u32 = 1 << 18;
/// Uniform flag: base stage `alphaFunc LT128` (pass `alpha < 0.5`): the shader inverts the
/// alpha fed to the `AlphaMode::Mask(0.5)` test (#278).
pub const Q3_FLAG_ALPHA_LT128: u32 = 1 << 19;
/// Uniform flag (pipeline key): a translucent surface writes depth (explicit `depthWrite`).
pub const Q3_FLAG_DEPTH_WRITE_ON: u32 = 1 << 20;
/// Uniform flag (pipeline key): an opaque surface writes no depth (no stage writes depth).
pub const Q3_FLAG_DEPTH_WRITE_OFF: u32 = 1 << 21;
/// Uniform flag (pipeline key): first stage `depthFunc equal`.
pub const Q3_FLAG_DEPTH_EQUAL: u32 = 1 << 22;
/// Uniform flag: the surface receives ET's brush fog pass (`RB_FogPass`: `fogPass` set, i.e.
/// sort `<= seeThrough` or `surfaceparm fog`, and no `nofog`) inside localized fog volumes
/// (#279). Volumes are synced into [`Q3EnhancedUniform::fog_volumes`].
pub const Q3_FLAG_FOG_PASS: u32 = 1 << 23;
/// Uniform flag (pipeline key): draw nothing (`remapShader` to a `surfaceparm nodraw` shader,
/// #286): every pass fails the depth test and writes no colour.
pub const Q3_FLAG_NODRAW: u32 = 1 << 24;
/// Uniform flag: stageless `fogparms` shader (the fog brush's own surfaces): ET draws only its
/// fog pass, so the surface shows the projected fog colour / alpha and is otherwise invisible.
pub const Q3_FLAG_FOG_ONLY: u32 = 1 << 25;
/// Uniform flag: base stage has `tcMod` (scale/scroll/rotate/turb/stretch/affine) or `tcGen`
/// lightmap/vector overrides.
pub const Q3_FLAG_HAS_TC_MOD: u32 = 1 << 26;
/// Uniform flag: material uses `AlphaMode::Mask` (Bevy already enables `MAY_DISCARD`, so
/// `distanceCull` shares the masked shader permutation without adding `Q3_DISTANCE_CULL`).
pub const Q3_FLAG_ALPHA_MASK: u32 = 1 << 27;
/// Uniform flag (pipeline key): shader `polygonOffset` (decals such as `snow_track03` on
/// fueldump's non-planar terrain): pull the surface toward the camera with a slope-scaled depth
/// bias like ET's `glPolygonOffset(r_offsetFactor -1, r_offsetUnits -2)`.
pub const Q3_FLAG_POLYGON_OFFSET: u32 = 1 << 28;
/// Uniform flag: additive (`AlphaMode::Add`) surface in a fogged map. Bevy's `fog_enabled` is
/// kept off so distance fog never mixes `fog.base_color` into black transparent regions (which
/// turns distant additive light cones like Battery's lighthouse beam into solid fog-coloured
/// boxes); instead `q3_enhanced.wgsl` attenuates the additive output toward black by
/// `1 - fog_factor` (matching ET's `glFogfv(GL_FOG_COLOR, {0,0,0,1})` on additive stages).
pub const Q3_FLAG_ADDITIVE_FOG: u32 = 1 << 29;
/// Uniform flag: additive base stage followed by a pre-light alpha-blended overlay stage (e.g.
/// Battery's `ocean_0` / `ocean_0to1` / `ocean_1` and `radios_sd/screen_*_fx`). The surface is
/// promoted to `AlphaMode::Blend` and its final coverage alpha comes from the composited overlay
/// layers rather than Stage 0's alpha.
pub const Q3_FLAG_LAYER_COVERAGE: u32 = 1 << 30;
/// Uniform flag: surface receives ET's global display-space, view-forward-Z fog blend in
/// `q3_enhanced.wgsl` (for BSP `_fog` `fogParms`, `fogvars`, `CS_FOGVARS`, `CS_GLOBALFOGVARS`,
/// and underwater fog, #1). `StandardMaterial::fog_enabled` is kept `false` on
/// [`Q3EnhancedMaterial`] so Bevy's `main_pass_post_lighting_processing` never double-applies
/// linear radial `DistanceFog`.
pub const Q3_FLAG_GLOBAL_FOG: u32 = 1 << 31;

/// Water shader diagnostic view mode packed into `Q3EnhancedUniform::fog_info.w`: full shading.
pub const Q3_WATER_DEBUG_NONE: u32 = 0;
/// Water shader diagnostic view mode (`fog_info.w`): isolated water body (refraction + scatter +
/// authored sea layer).
pub const Q3_WATER_DEBUG_BODY: u32 = 1;
/// Water shader diagnostic view mode (`fog_info.w`): isolated reflection (Fresnel + SSR/sky +
/// specular).
pub const Q3_WATER_DEBUG_REFLECTION: u32 = 2;
/// Water shader diagnostic view mode (`fog_info.w`): optical/vertical depth heatmap.
pub const Q3_WATER_DEBUG_DEPTH: u32 = 3;
/// Water shader diagnostic view mode (`fog_info.w`): shoreline contact foam mask & colour.
pub const Q3_WATER_DEBUG_FOAM: u32 = 4;

/// `glPolygonOffset` factor equivalent: wgpu's `slope_scale` multiplies the same per-pixel depth
/// slope as GL's factor. Reverse-Z flips the sign (positive = toward the camera).
pub const Q3_POLYGON_OFFSET_SLOPE_SCALE: f32 = 1.0;
/// `glPolygonOffset` units equivalent. GL's `-2` units are absolute steps of a 24-bit fixed-point
/// depth buffer; a `Depth32Float` reverse-Z constant bias is in float ULPs of the primitive's
/// depth (`2^(exponent - 23)`), so it takes ~256 of them to match ET at typical view distances.
pub const Q3_POLYGON_OFFSET_CONSTANT: i32 = 256;

/// Maximum number of localized BSP fog volumes (`LUMP_FOGS` brushes) a material projects.
pub const Q3_MAX_FOG_VOLUMES: usize = 8;

/// GPU wave code: static / CPU-evaluated generator (`noise` waves, constants).
pub const Q3_WAVE_NONE: u32 = 0;
/// GPU wave code: `sin`.
pub const Q3_WAVE_SIN: u32 = 1;
/// GPU wave code: `triangle`.
pub const Q3_WAVE_TRIANGLE: u32 = 2;
/// GPU wave code: `square`.
pub const Q3_WAVE_SQUARE: u32 = 3;
/// GPU wave code: `sawtooth`.
pub const Q3_WAVE_SAWTOOTH: u32 = 4;
/// GPU wave code: `inversesawtooth`.
pub const Q3_WAVE_INVERSE_SAWTOOTH: u32 = 5;

/// Visual Lab (`#188`) experimental uniform flag: use map-derived sky reflection tint.
pub const Q3_EXP_IBL: u32 = 1 << 0;
/// Visual Lab (`#189`) experimental uniform flag: directional BSP lightgrid shading.
pub const Q3_EXP_DIR_LIGHTGRID: u32 = 1 << 1;
/// Visual Lab (`#192`) experimental uniform flag: close-up procedural micro-detail.
pub const Q3_EXP_MICRO_DETAIL: u32 = 1 << 2;
/// Visual Lab (`#193`) experimental uniform flag: lightweight Parallax Occlusion Mapping.
pub const Q3_EXP_POM: u32 = 1 << 3;
/// Visual Lab (`#194`) experimental uniform flag: `SkyCeilingMap`-masked rain wetness & ripples.
pub const Q3_EXP_WEATHER_RAIN: u32 = 1 << 4;
/// Visual Lab (`#194`) experimental uniform flag: `SkyCeilingMap`-masked snow frost glint.
pub const Q3_EXP_WEATHER_SNOW: u32 = 1 << 5;
/// Visual Lab (`#195`) experimental uniform flag: vertex-stage foliage / banner wind sway
/// (`q3_foliage_sway.wgsl`; the sway vector is `exp_wind.xz`).
pub const Q3_EXP_FOLIAGE_SWAY: u32 = 1 << 6;
/// Visual Lab (`#195`) experimental uniform flag: foliage backlight translucency.
pub const Q3_EXP_FOLIAGE_BACKLIGHT: u32 = 1 << 7;
/// Visual Lab (`#196`) experimental uniform flag: depth-aware water foam & absorption.
pub const Q3_EXP_WATER_DEPTH: u32 = 1 << 8;
/// Visual Lab (`#196`) experimental uniform flag: procedural underwater caustics.
pub const Q3_EXP_UNDERWATER_CAUSTICS: u32 = 1 << 9;
/// Visual Lab (`#308`) experimental uniform flag: vertex-animated & enhanced surface waves.
pub const Q3_EXP_WATER_WAVES: u32 = 1 << 10;
/// Visual Lab experimental uniform flag: modulate `lightmap_light` by SSAO + ORM cavity AO.
pub const Q3_EXP_LIGHTMAP_AO: u32 = 1 << 11;
/// Visual Lab experimental uniform flag: hybrid real-time CSM sun + baked indirect GI split.
pub const Q3_EXP_HYBRID_SUN: u32 = 1 << 12;
/// Visual Lab experimental uniform flag: upgraded snow/concrete/foliage material realism.
pub const Q3_EXP_MATERIAL_REALISM: u32 = 1 << 13;
/// Visual Lab experimental uniform flag: physical distance/height aerial perspective haze.
pub const Q3_EXP_AERIAL_PERSPECTIVE: u32 = 1 << 14;
/// Visual Lab experimental uniform flag: in-shader water screen-space reflections (`r_expSsr`).
pub const Q3_EXP_WATER_SSR: u32 = 1 << 15;

/// Deluxemap flag in [`Q3EnhancedUniform::exp_info`] `.w` (Issue #9): `deluxemap_texture` holds a
/// valid directional baked-light atlas page matching this surface's lightmap UVs.
pub const Q3_DELUXE_ACTIVE: u32 = 1 << 0;

/// Eligibility metadata: material may receive close-up procedural micro-detail (`#192`).
pub const Q3_META_ALLOW_MICRO_DETAIL: u32 = 1 << 0;
/// Eligibility metadata: opaque static architectural wall eligible for POM (`#193`).
pub const Q3_META_ALLOW_POM: u32 = 1 << 1;
/// Eligibility metadata: explicitly non-solid / alpha-masked foliage or banner (`#195`).
pub const Q3_META_ALLOW_FOLIAGE_SWAY: u32 = 1 << 2;
/// Eligibility metadata: foliage/banner eligible for sun backlight wrap (`#195`).
pub const Q3_META_ALLOW_FOLIAGE_BACKLIGHT: u32 = 1 << 3;
/// Eligibility metadata: dynamic model (character/weapon/prop) receiving BSP lightgrid (`#189`).
pub const Q3_META_IS_DYNAMIC_MODEL: u32 = 1 << 4;
/// Eligibility metadata: baked-lit surface whose original PBR hint was metallic (`#188`).
pub const Q3_META_BAKED_METAL: u32 = 1 << 5;

/// `exp_lg_ambient.w` of a flat-tinted lightgrid variant: `exp_lg_ambient.rgb` holds the linear
/// flat tint as the local-brightness hint of the Visual Lab IBL weight (`#188`). Directional
/// lightgrid data uses `w = 1.0`; `w = 0.0` means no lightgrid data.
pub const Q3_LG_FLAT_HINT: f32 = 0.25;

/// Visual Lab surface category codes packed into `Q3EnhancedUniform::exp_info.y`.
pub const Q3_SURF_NEUTRAL: u32 = 0;
pub const Q3_SURF_STONE: u32 = 1;
pub const Q3_SURF_METAL: u32 = 2;
pub const Q3_SURF_WOOD: u32 = 3;
pub const Q3_SURF_DIRT: u32 = 4;
pub const Q3_SURF_CLOTH: u32 = 5;
pub const Q3_SURF_FOLIAGE: u32 = 6;
pub const Q3_SURF_SNOW: u32 = 7;

/// Maximum number of extra (non-base, non-lightmap) stages composited per material.
pub const Q3_MAX_STAGE_LAYERS: usize = 3;

/// Layer flag: the layer slot is in use.
pub const Q3_LAYER_ACTIVE: u32 = 1 << 0;
/// Layer flag: layer colour is modulated by vertex RGB (`rgbGen vertex` / `exactVertex`).
pub const Q3_LAYER_RGB_VERTEX: u32 = 1 << 1;
/// Layer flag: layer alpha is modulated by vertex alpha (`alphaGen vertex`).
pub const Q3_LAYER_ALPHA_VERTEX: u32 = 1 << 2;
/// Layer flag: layer alpha is modulated by `1 - vertex alpha` (`alphaGen oneMinusVertex`).
pub const Q3_LAYER_ALPHA_ONE_MINUS_VERTEX: u32 = 1 << 3;
/// Layer flag: additive layer composited after lighting (unlit glow / shine).
pub const Q3_LAYER_POST_LIGHT: u32 = 1 << 4;

/// Stage extension flag ([`Q3StageExtUniform::modes`] `.x`): `tcGen vector` world projection.
pub const Q3_EXT_TCGEN_VECTOR: u32 = 1 << 0;
/// Stage extension flag: base stage `tcGen lightmap` on a texture (layers use `modes.w`).
pub const Q3_EXT_TCGEN_LIGHTMAP: u32 = 1 << 1;
/// Stage extension flag: `tcMod stretch` (wave in `tc_stretch`, `Q3_WAVE_*` in `modes.y`).
pub const Q3_EXT_STRETCH: u32 = 1 << 2;
/// Stage extension flag: `rgbGen oneMinusVertex`.
pub const Q3_EXT_RGB_ONE_MINUS_VERTEX: u32 = 1 << 3;
/// Stage extension flag: `alphaGen lightingSpecular` (per fragment).
pub const Q3_EXT_ALPHA_SPECULAR: u32 = 1 << 4;
/// Stage extension flag: `alphaGen portal` (range in `gen_params.x`).
pub const Q3_EXT_ALPHA_PORTAL: u32 = 1 << 5;
/// Stage extension flag: `alphaGen normalzfade` (`gen_params.yzw` = alpha, lowest, highest).
pub const Q3_EXT_ALPHA_NORMALZFADE: u32 = 1 << 6;
/// Stage extension flag: post-light layer blended against the lit colour with its full
/// `(src, dst)` factors in ET gamma space (instead of plain additive accumulation).
pub const Q3_EXT_POST_BLEND: u32 = 1 << 7;
/// Stage extension flag: `rgbGen entity` (entity `shaderRGBA` from the [`MeshTag`], #278).
pub const Q3_EXT_RGB_ENTITY: u32 = 1 << 8;
/// Stage extension flag: `rgbGen oneMinusEntity`.
pub const Q3_EXT_RGB_ONE_MINUS_ENTITY: u32 = 1 << 9;
/// Stage extension flag: `alphaGen entity`.
pub const Q3_EXT_ALPHA_ENTITY: u32 = 1 << 10;
/// Stage extension flag: `alphaGen oneMinusEntity`.
pub const Q3_EXT_ALPHA_ONE_MINUS_ENTITY: u32 = 1 << 11;
/// Stage extension flag: `clampmap` (clamped UV domain `[0, 1]`; collapses exterior derivatives
/// under `tcMod stretch` so high stretch factors do not sample smeared coarse mip borders).
pub const Q3_EXT_CLAMPMAP: u32 = 1 << 12;
/// Every entity-colour stage extension flag.
pub const Q3_EXT_ENTITY_MASK: u32 = Q3_EXT_RGB_ENTITY
    | Q3_EXT_RGB_ONE_MINUS_ENTITY
    | Q3_EXT_ALPHA_ENTITY
    | Q3_EXT_ALPHA_ONE_MINUS_ENTITY;

/// Layer texture-coordinate source: `tcGen base` (`UV_0`).
pub const Q3_TCGEN_BASE: u32 = 0;
/// Layer texture-coordinate source: `tcGen lightmap` (`UV_1`).
pub const Q3_TCGEN_LIGHTMAP: u32 = 1;
/// Layer texture-coordinate source: `tcGen environment` (view reflection).
pub const Q3_TCGEN_ENVIRONMENT: u32 = 2;

/// GPU parameters of one composited Q3 stage layer (mirrors `Q3StageLayer` in
/// `q3_enhanced.wgsl`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect, ShaderType)]
pub struct Q3StageLayerUniform {
    /// `x`: src blend factor code, `y`: dst blend factor code, `z`: `Q3_LAYER_*` flags,
    /// `w`: `Q3_TCGEN_*` source.
    pub modes: UVec4,
    /// CPU-evaluated `rgbGen` (`rgb`) / `alphaGen` (`a`) multiplier (const / wave), refreshed
    /// per frame for animated generators.
    pub color: Vec4,
    /// Static affine `tcMod` (`scale` / `transform` / `swap`): `u' = x*u + y*v`, `v' = z*u + w*v`.
    pub tc_matrix: Vec4,
    /// `xy`: static affine translation, `zw`: `tcMod scroll` speed.
    pub tc_offset: Vec4,
    /// `x`: `tcMod rotate` rad/s, `y`: turb amplitude, `z`: turb frequency, `w`: turb phase.
    pub tc_anim: Vec4,
}

impl Q3StageLayerUniform {
    /// Returns `true` if this layer needs per-frame time updates.
    #[must_use]
    pub fn is_time_animated(&self) -> bool {
        (self.modes.z & Q3_LAYER_ACTIVE) != 0
            && (self.tc_offset.z.abs() > 1e-6
                || self.tc_offset.w.abs() > 1e-6
                || self.tc_anim.x.abs() > 1e-6
                || self.tc_anim.y.abs() > 1e-6)
    }
}

/// Per-stage parameters beyond [`Q3StageLayerUniform`] (whose layout the sky shader shares):
/// `tcGen vector`, `tcMod stretch` and the per-fragment `rgbGen` / `alphaGen` modes (#278).
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect, ShaderType)]
pub struct Q3StageExtUniform {
    /// `x`: `Q3_EXT_*` flags, `y`: `tcMod stretch` `Q3_WAVE_*` code, `zw`: reserved.
    pub modes: UVec4,
    /// `tcGen vector` S axis (id Tech 3 Z-up world space).
    pub tc_vec_s: Vec4,
    /// `tcGen vector` T axis.
    pub tc_vec_t: Vec4,
    /// `tcMod stretch` waveform `(base, amplitude, phase, freq)`.
    pub tc_stretch: Vec4,
    /// `x`: `alphaGen portal` range, `yzw`: `alphaGen normalzfade` (alpha, lowest, highest).
    pub gen_params: Vec4,
}

/// One localized BSP fog volume projected onto surfaces (`RB_CalcFogTexCoords`, #279), in
/// id Tech 3 Z-up world space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect, ShaderType)]
pub struct Q3FogVolumeUniform {
    /// `xyz`: brush minimum corner, `w`: `fogParms` `tcScale` (`1 / depthForOpaque`).
    pub mins: Vec4,
    /// `xyz`: brush maximum corner, `w`: `1` when the volume has a visible fog surface.
    pub maxs: Vec4,
    /// Visible side plane: `xyz` outward normal, `w` distance.
    pub surface: Vec4,
    /// `rgb`: `fogParms` colour (display space, `tr.identityLight` 1).
    pub color: Vec4,
}

impl Q3FogVolumeUniform {
    /// GPU form of a [`super::fog::FogVolume`].
    #[must_use]
    pub fn from_volume(volume: &super::fog::FogVolume) -> Self {
        let tc_scale = 1.0 / volume.parms.depth_for_opaque.max(1.0);
        let c = volume.parms.color;
        Self {
            mins: volume.mins.extend(tc_scale),
            maxs: volume
                .maxs
                .extend(if volume.surface.is_some() { 1.0 } else { 0.0 }),
            surface: volume.surface.unwrap_or(Vec4::ZERO),
            color: Vec4::new(c.x, c.y, c.z, 1.0),
        }
    }
}

/// Type alias for ETGold's enhanced Quake 3 / W:ET PBR material.
pub type Q3EnhancedMaterial = ExtendedMaterial<StandardMaterial, Q3EnhancedExtension>;

/// GPU uniform payload bound at `@group(MATERIAL_BIND_GROUP) @binding(100)` for
/// [`Q3EnhancedExtension`].
///
/// All fields are packed into 16-byte aligned vectors/scalars matching `q3_enhanced.wgsl`.
#[derive(Clone, Copy, Debug, Reflect, ShaderType)]
pub struct Q3EnhancedUniform {
    /// `x`: scroll U speed, `y`: scroll V speed, `z`: rotate rad/s, `w`: turbulence amplitude.
    pub tc_mod_a: Vec4,
    /// `x`: turbulence frequency, `y`: turbulence phase, `z`: UV scale U, `w`: UV scale V.
    pub tc_mod_b: Vec4,
    /// `xyz`: water tint RGB, `w`: Fresnel reflection strength.
    pub water_tint: Vec4,
    /// `x`: elapsed seconds, `y`: lightmap exposure multiplier, `z`: water quality (`0..1`),
    /// `w`: emissive pulse boost.
    pub runtime: Vec4,
    /// Feature bitmask (`Q3_FLAG_*`).
    pub flags: u32,
    /// Night lighting amount in `0..=65535` fixed point (`render::night::NightLighting`,
    /// shared by every material): HDR glow boost, lit-window variation and damp night ground.
    pub night_q: u32,
    /// Bevy-space Y elevation of the liquid surface above a submerged camera (valid when
    /// `fog_info.z > 0` and [`Self::water_surface_valid`] != 0).
    pub water_surface_y: f32,
    /// Non-zero when [`Self::water_surface_y`] holds a valid liquid surface elevation.
    pub water_surface_valid: u32,
    /// CPU-evaluated base stage `rgbGen` (`rgb`) / `alphaGen` (`a`) multiplier.
    pub base_color_mod: Vec4,
    /// `x`: "ET unit light" scale (preset lightmap exposure) for baked vertex lighting and
    /// additive post-light layers, `y`: active layer count, `z`: `r_overBrightBits` display
    /// gain exponent (`tr.overbrightBits`, #285), `w`: stage clock offset in seconds
    /// (`remapShader` `timeOffset`, #286).
    pub light_params: Vec4,
    /// `distanceCull` fade: `x` = outer distance, `y` = `1 / (outer - inner)`, `z` = alpha
    /// threshold, `w` reserved.
    pub fade_params: Vec4,
    /// Extra composited stage layers.
    pub layers: [Q3StageLayerUniform; Q3_MAX_STAGE_LAYERS],
    /// Visual Lab (M7) & deluxemap (`#9`): `x` = active `Q3_EXP_*` flags, `y` = `Q3_SURF_*`
    /// category, `z` = `Q3_META_*` eligibility bits, `w` = `Q3_DELUXE_*` deluxemap flags.
    pub exp_info: UVec4,
    /// Visual Lab (M7): `x` = micro_detail_strength, `y` = pom_scale, `z` = weather_intensity,
    /// `w` = ibl_strength.
    pub exp_params: Vec4,
    /// Visual Lab (M7): `rgb` = linear map sky reflection tint, `a` = camera underwater (`0`/`1`).
    pub exp_sky_tint: Vec4,
    /// Visual Lab (M7): `xyz` = Bevy normalized direction toward sun, `w` = has `q3map_sun` (`0`/`1`).
    pub exp_sun_dir: Vec4,
    /// Visual Lab (M7): `xyz` = wind vector, `w` = water depth absorption scale.
    pub exp_wind: Vec4,
    /// Visual Lab (M7): `rgb` = linear map water fog tint, `a` = water fog valid/density.
    pub exp_water_fog: Vec4,
    /// Visual Lab (M7): `rgb` = directional lightgrid ambient linear, `a` = valid (`0`/`1`).
    pub exp_lg_ambient: Vec4,
    /// Visual Lab (M7): `rgb` = directional lightgrid directed linear, `a` = original metallic hint.
    pub exp_lg_directed: Vec4,
    /// Visual Lab (M7): `xyz` = directional lightgrid incoming direction (Bevy space), `w` = pad.
    pub exp_lg_dir: Vec4,
    /// Visual Lab (M7): `SkyCeilingMap` bounds `(origin_x, origin_z, inv_width, inv_depth)`.
    pub exp_ceiling_bounds: Vec4,
    /// Issue #10: `rgb` = linear map-derived interior reflection probe radiance for sheltered
    /// bunkers/interiors, `a` = `SkyCeilingMap` valid flag (`1.0` when `ceiling_texture` holds
    /// valid shelter heights for IBL masking, `0.0` otherwise).
    pub exp_interior_probe: Vec4,
    /// Issue #12: `xyz` = Bevy-space 3D relative BSP lightgrid irradiance gradient per Quake unit
    /// for smooth spatial shading across large dynamic model hulls, `w` = hull clamp radius in
    /// Quake units (`0.0` = disabled for viewmodels and merged static batches).
    pub exp_lg_grad: Vec4,
    /// GPU `rgbGen wave` generators `(base, amplitude, phase, freq)`: `[0]` = base stage,
    /// `[1..=3]` = composited layers 0..2 (#203).
    pub rgb_waves: [Vec4; Q3_MAX_STAGE_LAYERS + 1],
    /// GPU `alphaGen wave` generators, laid out like [`Self::rgb_waves`].
    pub alpha_waves: [Vec4; Q3_MAX_STAGE_LAYERS + 1],
    /// `Q3_WAVE_*` codes: `x` = base stage, `yzw` = layers 0..2; bits `0..4` hold the `rgbGen`
    /// function, bits `4..8` the `alphaGen` function ([`Q3_WAVE_NONE`] = static / CPU).
    pub wave_funcs: UVec4,
    /// Base stage static affine `tcMod` (`scale` / `transform` / `swap`):
    /// `u' = x*u + y*v`, `v' = z*u + w*v`.
    pub base_tc_matrix: Vec4,
    /// `xy`: base stage static affine translation, `zw`: reserved.
    pub base_tc_offset: Vec4,
    /// Stage extensions: `[0]` = base stage, `[1..=3]` = composited layers 0..2.
    pub stage_ext: [Q3StageExtUniform; Q3_MAX_STAGE_LAYERS + 1],
    /// `x`: active [`Self::fog_volumes`] count, `y`: volume set generation,
    /// `z`: camera submersion medium (`0` = air, `1` = water, `2` = slime, `3` = lava),
    /// `w`: water diagnostic view mode ([`Q3_WATER_DEBUG_NONE`]..=[`Q3_WATER_DEBUG_FOAM`]).
    pub fog_info: UVec4,
    /// Localized fog volumes of the map (only read under [`Q3_FLAG_FOG_PASS`]).
    pub fog_volumes: [Q3FogVolumeUniform; Q3_MAX_FOG_VOLUMES],
}

impl Default for Q3EnhancedUniform {
    fn default() -> Self {
        Self {
            tc_mod_a: Vec4::ZERO,
            tc_mod_b: Vec4::new(0.0, 0.0, 1.0, 1.0),
            water_tint: Vec4::new(0.42, 0.66, 0.78, 0.90),
            runtime: Vec4::new(-1.0, 1.1, 0.55, 1.0),
            flags: 0,
            night_q: 0,
            water_surface_y: 0.0,
            water_surface_valid: 0,
            base_color_mod: Vec4::ONE,
            light_params: Vec4::new(1.0, 0.0, 0.0, 0.0),
            fade_params: Vec4::ZERO,
            layers: [Q3StageLayerUniform::default(); Q3_MAX_STAGE_LAYERS],
            exp_info: UVec4::ZERO,
            exp_params: Vec4::ZERO,
            exp_sky_tint: Vec4::new(0.55, 0.72, 0.88, 0.0),
            exp_sun_dir: Vec4::new(0.4, 0.85, 0.35, 0.0),
            exp_wind: Vec4::new(18.0, 0.0, 8.0, 0.014),
            exp_water_fog: Vec4::new(0.06, 0.14, 0.18, 0.0),
            exp_lg_ambient: Vec4::ZERO,
            exp_lg_directed: Vec4::ZERO,
            exp_lg_dir: Vec4::new(0.0, 1.0, 0.0, 0.0),
            exp_ceiling_bounds: Vec4::ZERO,
            exp_interior_probe: Vec4::new(0.08, 0.075, 0.068, 0.0),
            exp_lg_grad: Vec4::ZERO,
            rgb_waves: [Vec4::ZERO; Q3_MAX_STAGE_LAYERS + 1],
            alpha_waves: [Vec4::ZERO; Q3_MAX_STAGE_LAYERS + 1],
            wave_funcs: UVec4::ZERO,
            base_tc_matrix: Vec4::new(1.0, 0.0, 0.0, 1.0),
            base_tc_offset: Vec4::ZERO,
            stage_ext: [Q3StageExtUniform::default(); Q3_MAX_STAGE_LAYERS + 1],
            fog_info: UVec4::ZERO,
            fog_volumes: [Q3FogVolumeUniform::default(); Q3_MAX_FOG_VOLUMES],
        }
    }
}

impl Q3EnhancedUniform {
    /// Returns `true` if this material requires per-frame time updates in `runtime.x`.
    #[must_use]
    pub fn is_animated(&self) -> bool {
        (self.flags & (Q3_FLAG_IS_WATER | Q3_FLAG_HAS_WAVE_RGB | Q3_FLAG_HAS_TC_TURB)) != 0
            || self.tc_mod_a.x.abs() > 1e-6
            || self.tc_mod_a.y.abs() > 1e-6
            || self.tc_mod_a.z.abs() > 1e-6
            || self
                .layers
                .iter()
                .any(Q3StageLayerUniform::is_time_animated)
            || self
                .stage_ext
                .iter()
                .any(|e| (e.modes.x & Q3_EXT_STRETCH) != 0)
    }
}

/// Compact pipeline specialization key of [`Q3EnhancedExtension`] (#203).
///
/// Specialization key of [`Q3EnhancedExtension`], carrying only true pipeline-state differences
/// (`depthWrite` / `depthFunc`, `nodraw`) and `Q3_DISTANCE_CULL` (for non-`Mask` surfaces using
/// `distanceCull`, keeping plain opaque walls `discard`-free for hardware Early-Z).
///
/// All other Q3 / Visual Lab features are evaluated under uniform control flow (`var<uniform> q3`)
/// in `q3_enhanced.wgsl` so map opening compiles a handful of shared pipelines instead of dozens
/// of serial shader permutations.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Q3EnhancedKey {
    /// `Q3EnhancedKey::*` bits.
    pub bits: u32,
}

impl Q3EnhancedKey {
    /// `distanceCull` foliage fade on a non-`Mask` surface: the only Q3-specific `discard`
    /// (`Q3_DISTANCE_CULL`). `AlphaMode::Mask` surfaces already have `MAY_DISCARD` and reuse it.
    pub const DISTANCE_CULL: u32 = 1 << 0;
    /// Pipeline state (no shader def): force depth writes on a translucent surface.
    pub const DEPTH_WRITE_ON: u32 = 1 << 8;
    /// Pipeline state (no shader def): disable depth writes on an opaque surface.
    pub const DEPTH_WRITE_OFF: u32 = 1 << 9;
    /// Pipeline state (no shader def): `depthFunc equal`.
    pub const DEPTH_EQUAL: u32 = 1 << 10;
    /// Pipeline state (no shader def): draw nothing ([`Q3_FLAG_NODRAW`]).
    pub const NODRAW: u32 = 1 << 13;
    /// Pipeline state (no shader def): `polygonOffset` depth bias ([`Q3_FLAG_POLYGON_OFFSET`]).
    pub const POLYGON_OFFSET: u32 = 1 << 14;

    /// `(bit, shader def)` table consumed by [`Self::shader_defs`].
    pub const SHADER_DEFS: [(u32, &'static str); 1] = [(Self::DISTANCE_CULL, "Q3_DISTANCE_CULL")];

    /// Derives the key from a material uniform.
    #[must_use]
    pub fn from_params(p: &Q3EnhancedUniform) -> Self {
        let mut bits = 0;
        // `AlphaMode::Mask` materials already compile with Bevy's `MAY_DISCARD` (which enables
        // the `distanceCull` block in `q3_enhanced.wgsl`), so only non-masked `distanceCull`
        // materials need an extra `Q3_DISTANCE_CULL` permutation.
        if (p.flags & Q3_FLAG_DISTANCE_CULL) != 0 && (p.flags & Q3_FLAG_ALPHA_MASK) == 0 {
            bits |= Self::DISTANCE_CULL;
        }
        if (p.flags & Q3_FLAG_DEPTH_WRITE_ON) != 0 {
            bits |= Self::DEPTH_WRITE_ON;
        }
        if (p.flags & Q3_FLAG_DEPTH_WRITE_OFF) != 0 {
            bits |= Self::DEPTH_WRITE_OFF;
        }
        if (p.flags & Q3_FLAG_DEPTH_EQUAL) != 0 {
            bits |= Self::DEPTH_EQUAL;
        }
        if (p.flags & Q3_FLAG_NODRAW) != 0 {
            bits |= Self::NODRAW;
        }
        if (p.flags & Q3_FLAG_POLYGON_OFFSET) != 0 {
            bits |= Self::POLYGON_OFFSET;
        }
        Self { bits }
    }

    /// Returns `true` if every bit of `bits` is set.
    #[must_use]
    pub const fn contains(self, bits: u32) -> bool {
        (self.bits & bits) == bits
    }

    /// Shader defs enabled by this key (empty for plain opaque single-stage surfaces).
    pub fn shader_defs(self) -> impl Iterator<Item = &'static str> {
        Self::SHADER_DEFS
            .into_iter()
            .filter(move |&(bit, _)| self.contains(bit))
            .map(|(_, def)| def)
    }
}

impl From<&Q3EnhancedExtension> for Q3EnhancedKey {
    fn from(extension: &Q3EnhancedExtension) -> Self {
        Self::from_params(&extension.params)
    }
}

/// Bevy [`MaterialExtension`] extending [`StandardMaterial`] with Quake 3 / W:ET shader effects.
///
/// Uses Bevy's bindless `#[data(...)]` + `#[bindless(index_table(...))]` layout so all
/// `Q3EnhancedMaterial` meshes share bindless slabs and merge via multi-draw-indirect on Vulkan,
/// DX12, and Metal, while falling back transparently to per-material `@binding(100..=109)` bind
/// groups on non-bindless GPUs.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
#[bind_group_data(Q3EnhancedKey)]
#[data(100, Q3EnhancedUniform, binding_array(101))]
#[bindless(index_table(range(100..110), binding(100)))]
pub struct Q3EnhancedExtension {
    /// Uniform parameters controlling `tcMod`, waves, lightmap balance, and reflective water.
    pub params: Q3EnhancedUniform,
    /// Texture of composited stage layer 0 (white fallback when unused).
    #[texture(101)]
    #[sampler(102)]
    pub layer0_texture: Option<Handle<Image>>,
    /// Texture of composited stage layer 1 (white fallback when unused).
    #[texture(103)]
    #[sampler(104)]
    pub layer1_texture: Option<Handle<Image>>,
    /// Texture of composited stage layer 2 (white fallback when unused).
    #[texture(105)]
    #[sampler(106)]
    pub layer2_texture: Option<Handle<Image>>,
    /// Visual Lab (`#194`): `SkyCeilingMap` `Rgba16Float` texture for rain wetness / snow glint.
    /// Read via `textureLoad` at mip 0 (no sampler binding; avoids bilinear sentinel bleed and
    /// saves a sampler slot under Metal/WebGPU's 16-sampler limit, `#343`).
    #[texture(107)]
    pub ceiling_texture: Option<Handle<Image>>,
    /// Baked directional deluxemap atlas page (`Rgba8Unorm`, linear, Issue #9): `RGB` encodes the
    /// dominant incoming light direction `L` in Bevy Y-up world space (`L * 0.5 + 0.5`), and `A`
    /// encodes the directionality weight `d` in `[0, 1]`. Shares `pbr_bindings::base_color_sampler`
    /// with half-texel UV clamping in `q3_enhanced.wgsl` to stay within Metal/WebGPU's 16-sampler
    /// limit (`#343`).
    #[texture(108)]
    pub deluxemap_texture: Option<Handle<Image>>,
    /// Visual Lab (`#193` / `#202`): height map for optional Parallax Occlusion Mapping.
    /// Shares `pbr_bindings::base_color_sampler` (repeating linear) to save a sampler slot
    /// (`#343`).
    #[texture(109)]
    pub height_texture: Option<Handle<Image>>,
}

impl bevy::render::render_resource::AsBindGroupShaderType<Q3EnhancedUniform>
    for Q3EnhancedExtension
{
    fn as_bind_group_shader_type(
        &self,
        _images: &bevy::render::render_asset::RenderAssets<bevy::render::texture::GpuImage>,
    ) -> Q3EnhancedUniform {
        self.params
    }
}

impl Q3EnhancedExtension {
    /// Mutable access to the texture slot of composited layer `index`.
    pub fn layer_texture_mut(&mut self, index: usize) -> Option<&mut Option<Handle<Image>>> {
        match index {
            0 => Some(&mut self.layer0_texture),
            1 => Some(&mut self.layer1_texture),
            2 => Some(&mut self.layer2_texture),
            _ => None,
        }
    }
}

impl MaterialExtension for Q3EnhancedExtension {
    fn fragment_shader() -> ShaderRef {
        Q3_ENHANCED_SHADER_HANDLE.into()
    }

    fn deferred_fragment_shader() -> ShaderRef {
        Q3_ENHANCED_SHADER_HANDLE.into()
    }

    /// Depth / normal prepass and shadow passes run `q3_enhanced.wgsl`'s prepass entry, so
    /// alpha-tested surfaces cut out with the main pass's base `tcMod`, `alphaGen` and
    /// `alphaFunc LT128` instead of Bevy's plain base-texture test (#278).
    fn prepass_fragment_shader() -> ShaderRef {
        Q3_ENHANCED_SHADER_HANDLE.into()
    }

    fn specialize(
        _pipeline: &MaterialExtensionPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        layout: &MeshVertexBufferLayoutRef,
        key: MaterialExtensionKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        let mesh_key = key.mesh_key;
        let key = key.bind_group_data;
        // Foliage / banner batches with a sway weight attribute (#195) swap Bevy's mesh vertex
        // stage (forward, prepass and shadow passes) for the wind sway one.
        if let Some(sway_weight) = super::visual_lab::foliage_sway_vertex_attribute(layout)
            && let Some(buffer) = descriptor.vertex.buffers.first_mut()
        {
            buffer.attributes.push(sway_weight);
            descriptor.vertex.shader = super::visual_lab::Q3_FOLIAGE_SWAY_SHADER_HANDLE;
        }
        let has_def = |defs: &[ShaderDefVal], name: &str| {
            defs.iter()
                .any(|d| matches!(d, ShaderDefVal::Bool(n, true) if n == name))
        };
        let is_prepass = has_def(&descriptor.vertex.shader_defs, "PREPASS_PIPELINE")
            && !has_def(&descriptor.vertex.shader_defs, "DEFERRED_PREPASS");
        let is_shadow_pass = is_prepass
            && (mesh_key.contains(MeshPipelineKey::UNCLIPPED_DEPTH_ORTHO)
                || (mesh_key.intersection(MeshPipelineKey::VIEW_PROJECTION_RESERVED_BITS)
                    != MeshPipelineKey::VIEW_PROJECTION_NONSTANDARD
                    && !mesh_key.intersects(
                        MeshPipelineKey::NORMAL_PREPASS | MeshPipelineKey::MOTION_VECTOR_PREPASS,
                    )));
        // Opaque `distanceCull` materials have no `MAY_DISCARD`, so Bevy omits the fragment
        // stage on depth-only camera prepasses (`targets.is_empty()`). Attach our prepass
        // fragment shader so `q3_prepass_alpha_discard` still culls faded geometry in the camera
        // depth prepass (the material bind group is already bound via `prepass_reads_material`).
        if is_prepass
            && !is_shadow_pass
            && descriptor.fragment.is_none()
            && key.contains(Q3EnhancedKey::DISTANCE_CULL)
        {
            descriptor.fragment = Some(FragmentState {
                shader: Q3_ENHANCED_SHADER_HANDLE,
                shader_defs: descriptor.vertex.shader_defs.clone(),
                targets: Vec::new(),
                ..default()
            });
        }
        let mut main_pass = !is_prepass;
        if let Some(fragment) = descriptor.fragment.as_mut()
            && fragment.shader == Q3_ENHANCED_SHADER_HANDLE
        {
            // Main forward pass or the deferred G-buffer pass (the full material shader).
            main_pass = !has_def(&fragment.shader_defs, "PREPASS_PIPELINE")
                || has_def(&fragment.shader_defs, "DEFERRED_PREPASS");
            let has_tangents = has_def(&fragment.shader_defs, "VERTEX_TANGENTS");
            if main_pass {
                // Bevy PBR only samples `normal_map_texture` under `VERTEX_TANGENTS`; keeping
                // `STANDARD_MATERIAL_NORMAL_MAP` on tangentless meshes (e.g. lean/deformed
                // batches) compiles a redundant shader permutation and skips double-sided normal
                // flipping.
                if !has_tangents {
                    fragment.shader_defs.retain(|d| {
                        !matches!(d, ShaderDefVal::Bool(n, _) if n == "STANDARD_MATERIAL_NORMAL_MAP")
                    });
                }
            } else {
                // Non-deferred prepasses (depth-only, shadow, and SSAO `NORMAL_PREPASS`) never
                // need lightmaps, tangents, relief mapping, or procedural normal-map fetches:
                // - Depth/shadow prepasses only run `q3_prepass_alpha_discard`.
                // - `NORMAL_PREPASS` is used solely by SSAO (`Ultra`), where smooth geometric
                //   vertex normals avoid Sobel bump speckling while eliminating normal-map
                //   fetches, TBN math, and pipeline splits across opaque world/model batches.
                //   (Visual Lab SSR uses `DeferredPrepass`, where `main_pass == true`.)
                // Keep `VERTEX_UVS_B` so `distanceCull` radix (`UV_1.x`) and `tcGen lightmap`
                // work in depth and shadow prepasses (#345).
                fragment.shader_defs.retain(|d| {
                    !matches!(
                        d,
                        ShaderDefVal::Bool(n, _)
                            if matches!(
                                &**n,
                                "STANDARD_MATERIAL_NORMAL_MAP"
                                    | "LIGHTMAP"
                                    | "VERTEX_TANGENTS"
                                    | "RELIEF_MAPPING"
                                    | "STANDARD_MATERIAL_DIFFUSE_TRANSMISSION"
                                    | "STANDARD_MATERIAL_SPECULAR_TRANSMISSION"
                            )
                    )
                });
                // Bevy pushes `"VERTEX_UVS"` once for UV_0 and again for UV_1; deduplicate so
                // meshes with and without UV_1 hash to the exact same `ShaderCache` entry.
                let mut seen_defs: Vec<ShaderDefVal> =
                    Vec::with_capacity(fragment.shader_defs.len());
                fragment.shader_defs.retain(|d| {
                    if seen_defs.contains(d) {
                        false
                    } else {
                        seen_defs.push(d.clone());
                        true
                    }
                });
            }
            // Emit `Q3_DISTANCE_CULL` on both main/deferred and camera prepass pipelines when
            // `MAY_DISCARD` is not already present (`@if(Q3_DISTANCE_CULL || MAY_DISCARD)`).
            if !is_shadow_pass && !has_def(&fragment.shader_defs, "MAY_DISCARD") {
                fragment
                    .shader_defs
                    .extend(key.shader_defs().map(Into::into));
            }
        }
        // Stage `depthWrite` / `depthFunc` (#278, #345): main / deferred passes apply the full
        // depth state; camera depth prepasses also honour `DEPTH_WRITE_OFF` so non-depth-writing
        // opaque surfaces never pollute the scene depth buffer, while shadow passes keep Bevy's
        // depth state.
        if let Some(depth) = descriptor.depth_stencil.as_mut() {
            if main_pass {
                apply_q3_depth_state(key, depth);
            } else if !is_shadow_pass && key.contains(Q3EnhancedKey::DEPTH_WRITE_OFF) {
                depth.depth_write_enabled = Some(false);
            }
            // `polygonOffset` (camera passes only; shadow maps keep Bevy's own bias). Bevy's
            // `StandardMaterial::depth_bias` sets only a constant, which in reverse-Z float depth
            // is a few ULPs and lets coplanar / intersecting terrain poke through decals.
            if !is_shadow_pass && key.contains(Q3EnhancedKey::POLYGON_OFFSET) {
                depth.bias.constant = depth.bias.constant.max(Q3_POLYGON_OFFSET_CONSTANT);
                depth.bias.slope_scale = Q3_POLYGON_OFFSET_SLOPE_SCALE;
            }
        }
        if key.contains(Q3EnhancedKey::NODRAW) {
            apply_q3_nodraw_state(descriptor);
        }
        Ok(())
    }
}

/// Pipeline state of [`Q3EnhancedKey::NODRAW`] (every pass, including prepass and shadows):
/// the depth test always fails and no colour or depth is written.
pub fn apply_q3_nodraw_state(descriptor: &mut RenderPipelineDescriptor) {
    if let Some(depth) = descriptor.depth_stencil.as_mut() {
        depth.depth_compare = Some(CompareFunction::Never);
        depth.depth_write_enabled = Some(false);
    }
    if let Some(fragment) = descriptor.fragment.as_mut() {
        for target in fragment.targets.iter_mut().flatten() {
            target.write_mask = ColorWrites::empty();
        }
    }
}

/// [`MeshTag`] carrying an entity's `shaderRGBA` (`refEntity_t::shaderRGBA`) for
/// `rgbGen` / `alphaGen entity` stages (#278). The colour is stored bit-inverted so untagged
/// meshes (tag `0`) read opaque white, the colour ETGold assumed before.
#[must_use]
pub fn entity_color_mesh_tag(shader_rgba: [u8; 4]) -> MeshTag {
    MeshTag::new(!u32::from_le_bytes(shader_rgba))
}

/// CPU mirror of the shader's entity colour decode (`unpack4x8unorm(~tag)`).
#[must_use]
pub fn entity_color_from_mesh_tag(tag: u32) -> Vec4 {
    let [r, g, b, a] = (!tag).to_le_bytes();
    Vec4::new(r.into(), g.into(), b.into(), a.into()) / 255.0
}

/// Applies the [`Q3EnhancedKey`] depth bits to a pipeline's depth state. Bevy uses reverse-Z,
/// so ET's default `GL_LEQUAL` is `GreaterEqual` and `depthFunc equal` stays `Equal`.
pub fn apply_q3_depth_state(
    key: Q3EnhancedKey,
    depth: &mut bevy::render::render_resource::DepthStencilState,
) {
    if key.contains(Q3EnhancedKey::DEPTH_WRITE_ON) {
        depth.depth_write_enabled = Some(true);
    }
    if key.contains(Q3EnhancedKey::DEPTH_WRITE_OFF) {
        depth.depth_write_enabled = Some(false);
    }
    if key.contains(Q3EnhancedKey::DEPTH_EQUAL) {
        depth.depth_compare = Some(CompareFunction::Equal);
    }
}

/// Map a Quake 3 / W:ET [`CullMode`] to Bevy `(cull_mode, double_sided)`.
///
/// - `CullMode::Front` (`CT_FRONT_SIDED`): renders front faces, culls back faces (`Some(Face::Back)`).
/// - `CullMode::Back` (`CT_BACK_SIDED`): renders back faces, culls front faces (`Some(Face::Front)`).
/// - `CullMode::None`: renders both sides with normal flipping (`None`, `double_sided = true`).
#[must_use]
pub const fn map_cull_mode(cull: CullMode) -> (Option<Face>, bool) {
    match cull {
        CullMode::Front => (Some(Face::Back), false),
        CullMode::Back => (Some(Face::Front), false),
        CullMode::None => (None, true),
    }
}

/// Returns `true` for `blendFunc GL_ZERO GL_ONE_MINUS_SRC_COLOR` (`dst * (1 - src)`).
#[must_use]
pub fn is_inverse_filter(blend: BlendFunc) -> bool {
    matches!(
        (blend.src, blend.dst),
        (BlendFactor::Zero, BlendFactor::OneMinusSrcColor)
    )
}

/// `blendFunc` of the first visible stage when it blends against the world (i.e. it is the
/// shader's first stage; after a `$lightmap` stage it blends against the lightmap instead).
#[must_use]
pub fn world_blend_func(shader: &ShaderDef) -> Option<BlendFunc> {
    let first = shader.stages.first()?;
    if matches!(first.map, Some(MapSource::Lightmap)) {
        return None;
    }
    first.blend_func
}

/// Returns `true` for standard alpha-blending (`blendFunc blend` / premultiplied) that covers
/// the framebuffer proportionally to source alpha rather than purely adding or multiplying.
#[must_use]
const fn is_alpha_blend(blend: BlendFunc) -> bool {
    matches!(
        (blend.src, blend.dst),
        (BlendFactor::SrcAlpha, BlendFactor::OneMinusSrcAlpha)
            | (BlendFactor::One, BlendFactor::OneMinusSrcAlpha)
            | (BlendFactor::OneMinusSrcAlpha, BlendFactor::SrcAlpha)
    )
}

/// Returns `true` when Stage 0 is additive against the framebuffer (`GL_ONE GL_ONE` /
/// `GL_SRC_ALPHA GL_ONE`) and a subsequent visible stage covers it with an alpha blend
/// (`blendFunc blend`, e.g. `battery/ocean_*` and `radios_sd/screen_*_fx`).
#[must_use]
fn has_alpha_blend_overlay_after_additive_base(shader: &ShaderDef) -> bool {
    world_blend_func(shader).is_some_and(BlendFunc::is_additive)
        && shader.stages.iter().skip(1).any(|s| {
            !matches!(s.map, Some(MapSource::Lightmap)) && s.blend_func.is_some_and(is_alpha_blend)
        })
}

/// Returns `true` if the surface multiplies the framebuffer (`filter` / inverse filter).
#[must_use]
pub fn is_multiplicative_surface(shader: &ShaderDef) -> bool {
    world_blend_func(shader).is_some_and(|b| b.is_filter() || is_inverse_filter(b))
}

/// `AlphaMode::Mask` cutoff of `alphaFunc GT0` (`GL_GREATER 0`): one 8-bit alpha step.
pub const Q3_ALPHA_GT0_CUTOFF: f32 = 1.0 / 255.0;

/// Derive a Bevy [`AlphaMode`] from a compiled Quake 3 / W:ET [`ShaderDef`].
#[must_use]
pub fn map_alpha_mode(shader: &ShaderDef) -> AlphaMode {
    if is_fog_only_shader(shader) {
        return AlphaMode::Blend;
    }
    // Translucent liquid surfaces (`surfaceparm water`, e.g. Oasis `siwa_water` which combines
    // `blendFunc blend` + `alphaFunc GE128`) must use `AlphaMode::Blend` so Bevy renders them in
    // the transmissive/transparent pass after `view_transmission_texture` is populated rather
    // than in the opaque/alpha-mask pass.
    if shader.pbr_hint.is_water {
        return AlphaMode::Blend;
    }

    // Prefer the first non-lightmap stage when classifying transparency.
    let primary_stage = shader
        .stages
        .iter()
        .find(|s| !matches!(s.map, Some(MapSource::Lightmap)));

    if let Some(stage) = primary_stage {
        if let Some(alpha_func) = stage.alpha_func {
            return match alpha_func {
                // `GL_GREATER 0`: only fully transparent texels are rejected.
                AlphaFunc::Gt0 => AlphaMode::Mask(Q3_ALPHA_GT0_CUTOFF),
                // `LT128` passes `alpha < 0.5`: the shader inverts the tested alpha under
                // `Q3_FLAG_ALPHA_LT128`, so both share the `0.5` cutoff.
                AlphaFunc::Ge128 | AlphaFunc::Lt128 => AlphaMode::Mask(0.5),
            };
        }

        if matches!(stage.map, Some(MapSource::ImplicitMask(_))) {
            return AlphaMode::Mask(0.5);
        }

        // A stage's blendFunc only blends against the world when nothing is drawn beneath it,
        // i.e. when it is the first stage. After a `$lightmap` stage it blends against the
        // lightmap and the surface stays opaque.
        let is_first_stage = shader
            .stages
            .first()
            .is_some_and(|first| std::ptr::eq(first, stage));
        if is_first_stage && let Some(blend) = stage.blend_func {
            if blend.is_additive() {
                return if has_alpha_blend_overlay_after_additive_base(shader) {
                    AlphaMode::Blend
                } else {
                    AlphaMode::Add
                };
            }
            if blend.is_filter() || is_inverse_filter(blend) {
                // `blendFunc filter` decals multiply the framebuffer; inverse filters
                // (`GL_ZERO GL_ONE_MINUS_SRC_COLOR` tyre tracks) multiply by `1 - src`, which
                // the shader outputs under `Q3_FLAG_BASE_INVERT_FILTER`.
                return AlphaMode::Multiply;
            }
            if blend.is_translucent() {
                return AlphaMode::Blend;
            }
        }

        if matches!(stage.map, Some(MapSource::ImplicitBlend(_))) {
            return AlphaMode::Blend;
        }
    }

    if shader.pbr_hint.is_water
        || shader.pbr_hint.is_glass
        || (primary_stage.is_none() && shader.surface_parms.contains(SurfaceParms::TRANSLUCENT))
    {
        return AlphaMode::Blend;
    }

    AlphaMode::Opaque
}

/// Compute a Bevy material `depth_bias` from Q3 `polygonOffset` and `SortKey`.
#[must_use]
pub fn depth_bias_from_shader(shader: &ShaderDef) -> f32 {
    if shader.polygon_offset {
        return 4.0;
    }
    let key = shader.sort.as_f32();
    if key > 3.5 {
        // Subtle ordering hint for decals / banners / translucent layers. Keep strictly below 1.0
        // so `depth_bias as i32 == 0` in Bevy's `StandardMaterialKey` (avoiding extra Vulkan
        // pipelines per translucent sort key) while still biasing `Transparent3d` float sorting.
        ((key - 3.0) * 0.05).clamp(0.0, 0.95)
    } else {
        0.0
    }
}

/// Extract the primary visible (non-lightmap) stage from a [`ShaderDef`], if any.
#[must_use]
pub fn primary_diffuse_stage(shader: &ShaderDef) -> Option<&ShaderStage> {
    shader
        .stages
        .iter()
        .find(|s| !matches!(s.map, Some(MapSource::Lightmap)))
}

/// Returns `true` if a BSP lightmap should be attached to faces using `shader`.
///
/// ET:Legacy only modulates by a lightmap when the shader has a `$lightmap` / `implicit*`
/// stage; shaders without stages fall back to the default diffuse + lightmap shader.
/// Attaching a lightmap to any other shader (`rgbGen vertex` props, fullbright signs, water)
/// paints whatever the compiler left in that lightmap region (often black) over it.
#[must_use]
pub fn shader_uses_lightmap(shader: &ShaderDef) -> bool {
    if is_fog_only_shader(shader) {
        return false;
    }
    shader.stages.is_empty() || shader.expects_lightmap()
}

/// How a surface receives its baked (static) lighting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Q3LightingModel {
    /// Baked BSP lightmap (`$lightmap` stage on a lightmapped face).
    Lightmap,
    /// Baked lighting stored in BSP vertex colours: `$lightmap` / `implicit*` shaders on
    /// `LIGHTMAP_BY_VERTEX` faces (ET `rgbGen exactVertex` substitution) and `rgbGen vertex`
    /// / `exactVertex` stages.
    VertexLight,
    /// Real-time lighting only (`rgbGen lightingDiffuse`, water, glass).
    Realtime,
    /// Unlit: a stage without lightmap modulation is drawn at texture brightness in ET.
    Fullbright,
}

/// Selects the [`Q3LightingModel`] for `shader` on a face batch with/without a lightmap.
#[must_use]
pub fn lighting_model(shader: &ShaderDef, has_lightmap: bool) -> Q3LightingModel {
    let base_rgb = primary_diffuse_stage(shader).map_or(RgbGen::Identity, |s| s.rgb_gen);
    let vertex_rgb = matches!(base_rgb, RgbGen::Vertex | RgbGen::ExactVertex);

    if shader_uses_lightmap(shader) {
        return if has_lightmap {
            Q3LightingModel::Lightmap
        } else {
            Q3LightingModel::VertexLight
        };
    }
    // When Stage 0 uses `rgbGen vertex` (e.g. `battery/ocean_*` specular pass) but a later
    // alpha-blended albedo stage specifies a non-vertex `rgbGen` (e.g. `sea_bright_na` with
    // `rgbGen identity`), vertex colour only tints Stage 0 (`Q3_FLAG_VERTEX_TINT`) rather than
    // multiplying the entire composited surface.
    let vertex_overridden_by_layer = vertex_rgb
        && shader.stages.iter().skip(1).any(|s| {
            !matches!(s.map, Some(MapSource::Lightmap))
                && s.blend_func.is_some_and(is_alpha_blend)
                && !matches!(s.rgb_gen, RgbGen::Vertex | RgbGen::ExactVertex)
        });
    if vertex_rgb && !vertex_overridden_by_layer {
        return Q3LightingModel::VertexLight;
    }
    if shader.pbr_hint.is_water
        || shader.pbr_hint.is_glass
        || shader.is_sky()
        || matches!(
            base_rgb,
            RgbGen::LightingDiffuse | RgbGen::Entity | RgbGen::OneMinusEntity
        )
    {
        return Q3LightingModel::Realtime;
    }
    Q3LightingModel::Fullbright
}

/// How the BSP vertex RGB channel is encoded into `Mesh::ATTRIBUTE_COLOR`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VertexRgbUse {
    /// Neutral white (vertex RGB unused).
    Neutral,
    /// Calibrated linear HDR baked light (same curve as lightmaps).
    Light,
    /// Linearised albedo tint in `[0, 1]`.
    Tint,
}

/// Vertex colour encoding for a face batch.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VertexColorEncoding {
    /// RGB channel usage.
    pub rgb: VertexRgbUse,
    /// Whether vertex alpha is preserved (any stage uses `alphaGen vertex` / `oneMinusVertex`).
    pub alpha: bool,
    /// Lightmap overbright calibration used for [`VertexRgbUse::Light`].
    pub overbright: f32,
}

impl Default for VertexColorEncoding {
    fn default() -> Self {
        Self::NEUTRAL
    }
}

impl VertexColorEncoding {
    /// Neutral white encoding (vertex colours ignored).
    pub const NEUTRAL: Self = Self {
        rgb: VertexRgbUse::Neutral,
        alpha: false,
        overbright: 1.0,
    };

    /// Chooses the encoding for `shader` on a batch with/without a lightmap (issue #39):
    /// neutral white for `rgbGen identity`-style surfaces, calibrated vertex light for
    /// vertex-lit surfaces, an albedo tint for `rgbGen vertex` on lightmapped surfaces, and
    /// raw vertex alpha whenever a stage uses `alphaGen vertex`.
    #[must_use]
    pub fn for_shader(shader: &ShaderDef, has_lightmap: bool, overbright: f32) -> Self {
        let model = lighting_model(shader, has_lightmap);
        let stage_rgb_vertex = |s: &ShaderStage| {
            matches!(
                s.rgb_gen,
                RgbGen::Vertex | RgbGen::ExactVertex | RgbGen::OneMinusVertex
            )
        };
        let rgb = match model {
            Q3LightingModel::VertexLight => VertexRgbUse::Light,
            _ if shader.stages.iter().any(stage_rgb_vertex) => VertexRgbUse::Tint,
            _ => VertexRgbUse::Neutral,
        };
        let alpha = shader
            .stages
            .iter()
            .any(|s| matches!(s.alpha_gen, AlphaGen::Vertex | AlphaGen::OneMinusVertex));
        Self {
            rgb,
            alpha,
            overbright,
        }
    }

    /// Encodes one BSP RGBA8 vertex colour.
    #[must_use]
    pub fn encode(&self, rgba: [u8; 4]) -> [f32; 4] {
        let [r, g, b] = match self.rgb {
            VertexRgbUse::Neutral => [1.0; 3],
            VertexRgbUse::Light => super::lighting::lightmap_texel_to_linear_hdr(
                [rgba[0], rgba[1], rgba[2]],
                self.overbright,
            ),
            // ET colour-shifts every world vertex colour (`R_ColorShiftLightingBytes`), so
            // `rgbGen vertex` tints use the same normalised overbright curve (never above 1).
            VertexRgbUse::Tint => super::lighting::lightmap_texel_to_linear_hdr(
                [rgba[0], rgba[1], rgba[2]],
                self.overbright,
            ),
        };
        let a = if self.alpha {
            f32::from(rgba[3]) / 255.0
        } else {
            1.0
        };
        [r, g, b, a]
    }
}

/// Visible stages composited by [`Q3EnhancedMaterial`]: the base stage plus up to
/// [`Q3_MAX_STAGE_LAYERS`] following non-lightmap stages that reference an image.
#[derive(Debug, Clone, Default)]
pub struct Q3StagePlan<'a> {
    /// Base stage sampled through `StandardMaterial::base_color_texture`.
    pub base: Option<&'a ShaderStage>,
    /// Extra layers in draw order.
    pub layers: Vec<&'a ShaderStage>,
    /// Number of visible stages dropped because they exceed [`Q3_MAX_STAGE_LAYERS`].
    pub dropped: usize,
}

/// Builds the [`Q3StagePlan`] for `shader`.
#[must_use]
pub fn plan_stage_layers(shader: &ShaderDef) -> Q3StagePlan<'_> {
    let Some(base_idx) = shader
        .stages
        .iter()
        .position(|s| !matches!(s.map, Some(MapSource::Lightmap)))
    else {
        return Q3StagePlan::default();
    };

    let mut plan = Q3StagePlan {
        base: shader.stages.get(base_idx),
        ..Q3StagePlan::default()
    };
    for stage in &shader.stages[base_idx + 1..] {
        let visible = matches!(
            stage.map,
            Some(
                MapSource::Map(_)
                    | MapSource::ClampMap(_)
                    | MapSource::AnimMap { .. }
                    | MapSource::VideoMap(_)
                    | MapSource::WhiteImage
                    | MapSource::ImplicitMap(_)
                    | MapSource::ImplicitMask(_)
                    | MapSource::ImplicitBlend(_)
            )
        );
        if !visible {
            continue;
        }
        if plan.layers.len() < Q3_MAX_STAGE_LAYERS {
            plan.layers.push(stage);
        } else {
            plan.dropped += 1;
        }
    }
    plan
}

/// Texture paths (all `animMap` frames, or the single image) referenced by a stage.
#[must_use]
pub fn stage_texture_frames(stage: &ShaderStage) -> Vec<&str> {
    match &stage.map {
        Some(MapSource::AnimMap { frames, .. }) => frames.iter().map(String::as_str).collect(),
        Some(other) => other.primary_texture().into_iter().collect(),
        None => Vec::new(),
    }
}

/// Folds a stage's static `tcMod`s (`scale`, `transform`, `swap`) into an affine
/// `(tc_matrix, tc_offset.xy)` and collects time-based mods (`scroll`, `rotate`, `turb`).
///
/// Mods are folded in declaration order: a `scroll` velocity is carried through every later
/// Maximum absolute UV scroll speed (`tcMod scroll`) accepted from untrusted shaders (#376).
const MAX_TCMOD_SCROLL_RATE: f32 = 256.0;
/// Maximum absolute UV rotation speed in degrees/sec (`tcMod rotate`, #376).
const MAX_TCMOD_ROTATE_DEG_PER_SEC: f32 = 7200.0;
/// Maximum absolute UV turbulence amplitude (`tcMod turb`, #376).
const MAX_TCMOD_TURB_AMP: f32 = 16.0;
/// Maximum absolute UV turbulence frequency (`tcMod turb`, #376).
const MAX_TCMOD_TURB_FREQ: f32 = 256.0;
/// Maximum absolute `tcMod stretch` wave frequency (#376).
const MAX_TCMOD_WAVE_FREQ: f32 = 256.0;
/// Maximum `animMap` playback frequency in frames/sec (#376).
const MAX_ANIM_MAP_FREQ: f32 = 240.0;
/// Wrap period (seconds) for CPU shader wave clocks (1 hour, preserving sub-ms `f32` precision
/// on long matches while matching Bevy's `elapsed_secs_wrapped`, #376).
const SHADER_CLOCK_WRAP_SECS: f64 = 3600.0;

#[inline]
fn sanitize_tc_rate(value: f32, max_abs: f32) -> f32 {
    if value.is_finite() {
        value.clamp(-max_abs, max_abs)
    } else {
        0.0
    }
}

#[inline]
fn sanitize_tc_finite(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

/// Converts an `f64` elapsed render clock into a finite, precision-preserving `f32` clock
/// wrapped modulo [`SHADER_CLOCK_WRAP_SECS`] so long matches never drift on `f32` ULP steps
/// (`#376`).
#[inline]
#[must_use]
pub fn wrap_shader_clock_f32(elapsed_sec: f64) -> f32 {
    if !elapsed_sec.is_finite() || elapsed_sec < 0.0 {
        return 0.0;
    }
    elapsed_sec.rem_euclid(SHADER_CLOCK_WRAP_SECS) as f32
}

/// Selects the `animMap` frame index using full `f64` elapsed time and modular period wrapping so
/// long matches stay drift-free, while guarding zero/negative/non-finite/extreme frequencies
/// (`#376`).
#[must_use]
pub fn anim_map_frame_f64(time_sec: f64, frequency: f32, frame_count: usize) -> usize {
    if frame_count <= 1 || !time_sec.is_finite() || time_sec < 0.0 {
        return 0;
    }
    if !frequency.is_finite() || frequency <= 0.0 {
        return 0;
    }
    let freq = f64::from(frequency.min(MAX_ANIM_MAP_FREQ));
    let period = (frame_count as f64) / freq;
    if !period.is_finite() || period <= 0.0 {
        return 0;
    }
    let wrapped_t = time_sec.rem_euclid(period);
    let idx = (wrapped_t * freq).floor() as usize;
    idx % frame_count
}

/// static mod (`scroll` then `scale` scrolls at the scaled speed, like ET), so any sequence of
/// static mods and scrolls is exact. `rotate` / `turb` / `stretch` are applied after the affine
/// in the shader (exact for the common `scale` / `transform` first ordering). `entityTranslate`
/// scrolls by the entity's `shaderTexCoord`, which is zero for world surfaces.
#[must_use]
pub fn stage_tc_params(stage: &ShaderStage) -> (Vec4, Vec4, Vec4) {
    // u' = a*u + b*v + c ; v' = d*u + e*v + f
    let (mut a, mut b, mut c) = (1.0_f32, 0.0_f32, 0.0_f32);
    let (mut d, mut e, mut f) = (0.0_f32, 1.0_f32, 0.0_f32);
    let mut scroll = Vec2::ZERO;
    let mut anim = Vec4::ZERO;
    for tc_mod in &stage.tc_mods {
        match *tc_mod {
            TcMod::Scale { s, t } => {
                let s = sanitize_tc_finite(s, 1.0);
                let t = sanitize_tc_finite(t, 1.0);
                a *= s;
                b *= s;
                c *= s;
                d *= t;
                e *= t;
                f *= t;
                scroll = Vec2::new(
                    sanitize_tc_rate(scroll.x * s, MAX_TCMOD_SCROLL_RATE),
                    sanitize_tc_rate(scroll.y * t, MAX_TCMOD_SCROLL_RATE),
                );
            }
            TcMod::Transform {
                m00,
                m01,
                m10,
                m11,
                t0,
                t1,
            } => {
                let m00 = sanitize_tc_finite(m00, 1.0);
                let m01 = sanitize_tc_finite(m01, 0.0);
                let m10 = sanitize_tc_finite(m10, 0.0);
                let m11 = sanitize_tc_finite(m11, 1.0);
                let t0 = sanitize_tc_finite(t0, 0.0);
                let t1 = sanitize_tc_finite(t1, 0.0);
                // ET RB_CalcTransformTexCoords: s' = s*m00 + t*m10 + t0, t' = s*m01 + t*m11 + t1.
                let (na, nb, nc) = (a * m00 + d * m10, b * m00 + e * m10, c * m00 + f * m10 + t0);
                let (nd, ne, nf) = (a * m01 + d * m11, b * m01 + e * m11, c * m01 + f * m11 + t1);
                (a, b, c, d, e, f) = (na, nb, nc, nd, ne, nf);
                scroll = Vec2::new(
                    sanitize_tc_rate(scroll.x * m00 + scroll.y * m10, MAX_TCMOD_SCROLL_RATE),
                    sanitize_tc_rate(scroll.x * m01 + scroll.y * m11, MAX_TCMOD_SCROLL_RATE),
                );
            }
            TcMod::Swap => {
                (a, b, c, d, e, f) = (d, e, f, a, b, c);
                scroll = Vec2::new(scroll.y, scroll.x);
            }
            TcMod::Scroll { s, t } => {
                scroll = Vec2::new(
                    sanitize_tc_rate(
                        scroll.x + sanitize_tc_rate(s, MAX_TCMOD_SCROLL_RATE),
                        MAX_TCMOD_SCROLL_RATE,
                    ),
                    sanitize_tc_rate(
                        scroll.y + sanitize_tc_rate(t, MAX_TCMOD_SCROLL_RATE),
                        MAX_TCMOD_SCROLL_RATE,
                    ),
                );
            }
            TcMod::Rotate(deg_per_sec) => {
                let max_rad = MAX_TCMOD_ROTATE_DEG_PER_SEC.to_radians();
                let rad = sanitize_tc_rate(deg_per_sec, MAX_TCMOD_ROTATE_DEG_PER_SEC).to_radians();
                anim.x = sanitize_tc_rate(anim.x + rad, max_rad);
            }
            TcMod::Turb {
                amplitude,
                freq,
                phase,
                ..
            } => {
                anim.y = sanitize_tc_rate(amplitude, MAX_TCMOD_TURB_AMP);
                anim.z = sanitize_tc_rate(freq, MAX_TCMOD_TURB_FREQ);
                anim.w = sanitize_tc_finite(phase, 0.0);
            }
            // `stretch` is a time-varying scale about the centre ([`build_stage_ext`]).
            TcMod::Stretch(_) | TcMod::EntityTranslate => {}
        }
    }
    (
        Vec4::new(a, b, d, e),
        Vec4::new(c, f, scroll.x, scroll.y),
        anim,
    )
}

/// Builds the [`Q3StageExtUniform`] of a stage: `tcGen vector`, `tcMod stretch` and the
/// per-fragment `rgbGen oneMinusVertex` / `alphaGen lightingSpecular|portal|normalzfade`.
#[must_use]
pub fn build_stage_ext(stage: &ShaderStage) -> Q3StageExtUniform {
    let mut ext = Q3StageExtUniform::default();
    if matches!(stage.map, Some(MapSource::ClampMap(_))) {
        ext.modes.x |= Q3_EXT_CLAMPMAP;
    }
    match stage.tc_gen {
        TcGen::Vector { s, t } => {
            ext.modes.x |= Q3_EXT_TCGEN_VECTOR;
            ext.tc_vec_s = s.extend(0.0);
            ext.tc_vec_t = t.extend(0.0);
        }
        TcGen::Lightmap if !matches!(stage.map, Some(MapSource::Lightmap)) => {
            ext.modes.x |= Q3_EXT_TCGEN_LIGHTMAP;
        }
        _ => {}
    }
    // One `stretch` per stage is evaluated on the GPU (the last declared).
    if let Some(wave) = stage.tc_mods.iter().rev().find_map(|m| match m {
        TcMod::Stretch(w) => Some(*w),
        _ => None,
    }) {
        ext.modes.x |= Q3_EXT_STRETCH;
        ext.modes.y = gpu_wave_code(wave.func);
        // `noise` has no GPU form: freeze it at its base value.
        let amplitude = if is_cpu_wave(&wave) {
            0.0
        } else {
            sanitize_tc_finite(wave.amplitude, 0.0)
        };
        let base = sanitize_tc_finite(wave.base, 1.0);
        let phase = sanitize_tc_finite(wave.phase, 0.0);
        let freq = sanitize_tc_rate(wave.freq, MAX_TCMOD_WAVE_FREQ);
        ext.tc_stretch = Vec4::new(base, amplitude, phase, freq);
    }
    match stage.rgb_gen {
        RgbGen::OneMinusVertex => ext.modes.x |= Q3_EXT_RGB_ONE_MINUS_VERTEX,
        RgbGen::Entity => ext.modes.x |= Q3_EXT_RGB_ENTITY,
        RgbGen::OneMinusEntity => ext.modes.x |= Q3_EXT_RGB_ONE_MINUS_ENTITY,
        _ => {}
    }
    match stage.alpha_gen {
        AlphaGen::Entity => ext.modes.x |= Q3_EXT_ALPHA_ENTITY,
        AlphaGen::OneMinusEntity => ext.modes.x |= Q3_EXT_ALPHA_ONE_MINUS_ENTITY,
        AlphaGen::LightingSpecular => ext.modes.x |= Q3_EXT_ALPHA_SPECULAR,
        AlphaGen::Portal(range) => {
            ext.modes.x |= Q3_EXT_ALPHA_PORTAL;
            ext.gen_params.x = range;
        }
        AlphaGen::NormalZFade {
            alpha,
            threshold,
            range,
        } => {
            ext.modes.x |= Q3_EXT_ALPHA_NORMALZFADE;
            ext.gen_params = Vec4::new(ext.gen_params.x, alpha, threshold, range);
        }
        _ => {}
    }
    ext
}

/// Returns `true` if a stage blend only scales the destination (`dst * f(src)`: filters,
/// detail `GL_DST_COLOR GL_SRC_COLOR`, `GL_DST_COLOR GL_ONE`, ...). Such stages commute with
/// the `$lightmap` multiply, so they composite before lighting wherever they are declared.
#[must_use]
pub fn blend_scales_destination(blend: BlendFunc) -> bool {
    matches!(blend.src, BlendFactor::Zero | BlendFactor::DstColor)
        && matches!(
            blend.dst,
            BlendFactor::Zero
                | BlendFactor::One
                | BlendFactor::SrcColor
                | BlendFactor::OneMinusSrcColor
                | BlendFactor::SrcAlpha
                | BlendFactor::OneMinusSrcAlpha
        )
}

/// Returns `true` for post-light blends the shader may accumulate additively in linear space
/// (`dst * 1` and a source factor that does not read the destination).
#[must_use]
pub fn is_plain_additive(blend: Option<BlendFunc>) -> bool {
    blend.is_some_and(|b| {
        b.dst == BlendFactor::One
            && matches!(
                b.src,
                BlendFactor::One | BlendFactor::SrcAlpha | BlendFactor::SrcColor
            )
    })
}

/// Builds the GPU parameters of one composited layer at `time_sec`.
#[must_use]
pub fn build_stage_layer(stage: &ShaderStage, time_sec: f32) -> Q3StageLayerUniform {
    let blend = stage.blend_func;
    let (src, dst) = blend.map_or((1, 0), |b| {
        (blend_factor_code(b.src), blend_factor_code(b.dst))
    });

    let mut flags = Q3_LAYER_ACTIVE;
    if matches!(stage.rgb_gen, RgbGen::Vertex | RgbGen::ExactVertex) {
        flags |= Q3_LAYER_RGB_VERTEX;
    }
    match stage.alpha_gen {
        AlphaGen::Vertex => flags |= Q3_LAYER_ALPHA_VERTEX,
        AlphaGen::OneMinusVertex => flags |= Q3_LAYER_ALPHA_ONE_MINUS_VERTEX,
        _ => {}
    }
    if blend.is_some_and(BlendFunc::is_additive) {
        flags |= Q3_LAYER_POST_LIGHT;
    }
    let tcgen = match stage.tc_gen {
        TcGen::Lightmap => Q3_TCGEN_LIGHTMAP,
        TcGen::Environment => Q3_TCGEN_ENVIRONMENT,
        TcGen::Base | TcGen::Vector { .. } => Q3_TCGEN_BASE,
    };

    let (tc_matrix, tc_offset, tc_anim) = stage_tc_params(stage);
    Q3StageLayerUniform {
        modes: UVec4::new(src, dst, flags, tcgen),
        color: stage_color_mod(stage, time_sec),
        tc_matrix,
        tc_offset,
        tc_anim,
    }
}

/// CPU evaluation of a stage's non-vertex `rgbGen` / `alphaGen` (vertex terms are applied on
/// the GPU).
#[must_use]
pub fn stage_color_mod(stage: &ShaderStage, time_sec: f32) -> Vec4 {
    gen_color_mod(stage.rgb_gen, stage.alpha_gen, time_sec)
}

/// [`gen_color_mod`] for [`Q3EnhancedMaterial`] stages: `rgbGen` / `alphaGen entity` terms are
/// neutral (`1`) because `q3_enhanced.wgsl` multiplies the entity colour itself
/// ([`Q3_EXT_ENTITY_MASK`], #278).
#[must_use]
pub fn material_gen_color_mod(rgb_gen: RgbGen, alpha_gen: AlphaGen, time_sec: f32) -> Vec4 {
    let mut c = gen_color_mod(rgb_gen, alpha_gen, time_sec);
    if matches!(rgb_gen, RgbGen::Entity | RgbGen::OneMinusEntity) {
        c = Vec4::new(1.0, 1.0, 1.0, c.w);
    }
    if matches!(alpha_gen, AlphaGen::Entity | AlphaGen::OneMinusEntity) {
        c.w = 1.0;
    }
    c
}

/// [`stage_color_mod`] from the generators alone (no `ShaderStage` construction per frame).
#[must_use]
pub fn gen_color_mod(rgb_gen: RgbGen, alpha_gen: AlphaGen, time_sec: f32) -> Vec4 {
    let rgb = match rgb_gen {
        RgbGen::Vertex | RgbGen::ExactVertex | RgbGen::OneMinusVertex => glam::Vec3::ONE,
        other => evaluate_rgb_gen(&other, glam::Vec3::ONE, time_sec),
    };
    let a = match alpha_gen {
        AlphaGen::Vertex | AlphaGen::OneMinusVertex => 1.0,
        other => evaluate_alpha_gen(&other, 1.0, time_sec),
    };
    Vec4::new(rgb.x, rgb.y, rgb.z, a)
}

/// `Q3_WAVE_*` code of a waveform the shader evaluates from `globals.time`; `noise` stays on
/// the CPU ([`Q3_WAVE_NONE`]).
#[must_use]
pub const fn gpu_wave_code(func: WaveFunc) -> u32 {
    match func {
        WaveFunc::Sin => Q3_WAVE_SIN,
        WaveFunc::Triangle => Q3_WAVE_TRIANGLE,
        WaveFunc::Square => Q3_WAVE_SQUARE,
        WaveFunc::Sawtooth => Q3_WAVE_SAWTOOTH,
        WaveFunc::InverseSawtooth => Q3_WAVE_INVERSE_SAWTOOTH,
        WaveFunc::Noise => Q3_WAVE_NONE,
    }
}

/// Returns `true` if `wave` must be evaluated on the CPU (no GPU equivalent).
#[must_use]
pub const fn is_cpu_wave(wave: &WaveForm) -> bool {
    gpu_wave_code(wave.func) == Q3_WAVE_NONE
}

/// GPU wave parameters of a stage: `(Q3_WAVE_* codes, rgb wave, alpha wave)`; codes pack the
/// `rgbGen` function in bits `0..4` and the `alphaGen` function in bits `4..8`.
#[must_use]
pub fn stage_gpu_waves(rgb_gen: RgbGen, alpha_gen: AlphaGen) -> (u32, Vec4, Vec4) {
    let pack = |w: &WaveForm| Vec4::new(w.base, w.amplitude, w.phase, w.freq);
    let mut funcs = 0;
    let mut rgb = Vec4::ZERO;
    let mut alpha = Vec4::ZERO;
    if let RgbGen::Wave(wave) = rgb_gen {
        funcs |= gpu_wave_code(wave.func);
        rgb = pack(&wave);
    }
    if let AlphaGen::Wave(wave) = alpha_gen {
        funcs |= gpu_wave_code(wave.func) << 4;
        alpha = pack(&wave);
    }
    (funcs, rgb, alpha)
}

/// CPU mirror of `q3_wave` in `q3_enhanced.wgsl` (used by tests to pin GPU/CPU parity with
/// [`WaveForm::evaluate`]).
#[must_use]
pub fn gpu_wave_reference(code: u32, wave: Vec4, time_sec: f32) -> f32 {
    let raw = wave.z + time_sec * wave.w;
    let t = raw - raw.floor();
    let v = match code {
        Q3_WAVE_SIN => (t * std::f32::consts::TAU).sin(),
        Q3_WAVE_TRIANGLE => {
            if t < 0.25 {
                4.0 * t
            } else if t < 0.75 {
                2.0 - 4.0 * t
            } else {
                4.0 * t - 4.0
            }
        }
        Q3_WAVE_SQUARE => {
            if t < 0.5 {
                1.0
            } else {
                -1.0
            }
        }
        Q3_WAVE_SAWTOOTH => t,
        Q3_WAVE_INVERSE_SAWTOOTH => 1.0 - t,
        _ => return 1.0,
    };
    (wave.x + wave.y * v).clamp(0.0, 1.0)
}

/// Build the [`Q3EnhancedUniform`] from a [`ShaderDef`] and active [`RenderSettings`].
#[must_use]
pub fn extract_q3_uniform(
    shader: &ShaderDef,
    has_lightmap: bool,
    settings: &RenderSettings,
) -> Q3EnhancedUniform {
    let mut u = Q3EnhancedUniform {
        runtime: Vec4::new(-1.0, 1.0, settings.water_quality(), 1.0),
        ..Default::default()
    };

    if shader.pbr_hint.is_water {
        u.flags |= Q3_FLAG_IS_WATER;
    }
    if shader.pbr_hint.is_glass {
        u.flags |= Q3_FLAG_IS_GLASS;
    }
    if shader.pbr_hint.is_emissive {
        u.flags |= Q3_FLAG_IS_EMISSIVE;
    }
    if has_lightmap {
        u.flags |= Q3_FLAG_HAS_LIGHTMAP;
    }

    if let Some(stage) = primary_diffuse_stage(shader) {
        // Same folding as the composited layers: full static affine (`scale` / `transform` /
        // `swap`) plus scroll / rotate / turb (#278).
        let (tc_matrix, tc_offset, tc_anim) = stage_tc_params(stage);
        u.base_tc_matrix = tc_matrix;
        u.base_tc_offset = Vec4::new(tc_offset.x, tc_offset.y, 0.0, 0.0);
        u.tc_mod_a = Vec4::new(tc_offset.z, tc_offset.w, tc_anim.x, tc_anim.y);
        u.tc_mod_b = Vec4::new(tc_anim.z, tc_anim.w, 1.0, 1.0);
        if stage
            .tc_mods
            .iter()
            .any(|m| matches!(m, TcMod::Turb { .. }))
        {
            u.flags |= Q3_FLAG_HAS_TC_TURB;
        }
        u.stage_ext[0] = build_stage_ext(stage);
        if stage.alpha_func == Some(AlphaFunc::Lt128) {
            u.flags |= Q3_FLAG_ALPHA_LT128;
        }

        if matches!(stage.rgb_gen, RgbGen::Wave(_)) || matches!(stage.alpha_gen, AlphaGen::Wave(_))
        {
            u.flags |= Q3_FLAG_HAS_WAVE_RGB;
        }
    }

    let model = lighting_model(shader, has_lightmap);
    match model {
        Q3LightingModel::VertexLight => u.flags |= Q3_FLAG_VERTEX_LIGHT | Q3_FLAG_BAKED_LIGHT,
        Q3LightingModel::Fullbright => u.flags |= Q3_FLAG_FULLBRIGHT,
        Q3LightingModel::Lightmap => u.flags |= Q3_FLAG_BAKED_LIGHT,
        Q3LightingModel::Realtime => {}
    }
    u.flags = preset_shader_flags(u.flags, settings);
    u.light_params.x = settings.lightmap_exposure();
    if let Some(cull) = shader.distance_cull {
        u.flags |= Q3_FLAG_DISTANCE_CULL;
        u.fade_params = Vec4::new(cull.outer, cull.inv_range(), cull.alpha_threshold, 0.0);
    }

    let plan = plan_stage_layers(shader);
    if let Some(base) = plan.base {
        u.base_color_mod = material_gen_color_mod(base.rgb_gen, base.alpha_gen, 0.0);
        if model != Q3LightingModel::VertexLight
            && matches!(base.rgb_gen, RgbGen::Vertex | RgbGen::ExactVertex)
        {
            u.flags |= Q3_FLAG_VERTEX_TINT;
        }
        match base.alpha_gen {
            AlphaGen::Vertex => u.flags |= Q3_FLAG_BASE_ALPHA_VERTEX,
            AlphaGen::OneMinusVertex => u.flags |= Q3_FLAG_BASE_ALPHA_ONE_MINUS_VERTEX,
            _ => {}
        }
        if base.tc_gen == TcGen::Environment {
            u.flags |= Q3_FLAG_BASE_TCGEN_ENV;
        }
    }
    let post_light = plan_post_light_layers(shader, &plan.layers);
    let post_blend = post_light
        .iter()
        .zip(plan.layers.iter())
        .any(|(&post, stage)| post && !is_plain_additive(stage.blend_func));
    for (idx, (slot, stage)) in u.layers.iter_mut().zip(plan.layers.iter()).enumerate() {
        *slot = build_stage_layer(stage, 0.0);
        slot.color = material_gen_color_mod(stage.rgb_gen, stage.alpha_gen, 0.0);
        u.stage_ext[idx + 1] = build_stage_ext(stage);
        if post_light[idx] {
            slot.modes.z |= Q3_LAYER_POST_LIGHT;
            // Any post-light layer that reads the lit colour (screen blends, decals after the
            // lightmap) switches every post-light layer to ordered full-factor blending.
            if post_blend {
                u.stage_ext[idx + 1].modes.x |= Q3_EXT_POST_BLEND;
            }
        } else {
            slot.modes.z &= !Q3_LAYER_POST_LIGHT;
        }
    }
    if plan.dropped > 0 {
        tracing::warn!(
            shader = %shader.name,
            dropped = plan.dropped,
            max_layers = Q3_MAX_STAGE_LAYERS,
            "shader has more visible stages than the material composites; extra stages are not drawn"
        );
    }
    // `rgbGen wave` / `alphaGen wave` run on the GPU from `globals.time` (#203); the static
    // `base_color_mod` / layer `color` keep the t = 0 value for `noise` (CPU-updated) waves.
    // Slot 0 is the base stage; plans without a base stage have no layers either.
    let mut wave_funcs = [0_u32; Q3_MAX_STAGE_LAYERS + 1];
    let stages = plan
        .base
        .into_iter()
        .chain(plan.layers.iter().copied())
        .enumerate();
    for (slot, stage) in stages {
        let (funcs, rgb, alpha) = stage_gpu_waves(stage.rgb_gen, stage.alpha_gen);
        wave_funcs[slot] = funcs;
        u.rgb_waves[slot] = rgb;
        u.alpha_waves[slot] = alpha;
    }
    u.wave_funcs = UVec4::from_array(wave_funcs);
    u.light_params.y = plan.layers.len() as f32;
    if (u.flags & Q3_FLAG_BASE_TCGEN_ENV) != 0
        || u.layers
            .iter()
            .any(|l| (l.modes.z & Q3_LAYER_ACTIVE) != 0 && l.modes.w == Q3_TCGEN_ENVIRONMENT)
    {
        u.flags |= Q3_FLAG_NEEDS_ENV_UV;
    }

    if let Some(blend) = world_blend_func(shader) {
        if is_inverse_filter(blend) {
            u.flags |= Q3_FLAG_BASE_INVERT_FILTER | Q3_FLAG_BASE_OPAQUE_ALPHA;
        } else if blend.is_filter() {
            u.flags |= Q3_FLAG_BASE_OPAQUE_ALPHA;
        }
    }
    u.flags |= depth_state_flags(shader);
    if receives_fog_pass(shader) {
        u.flags |= Q3_FLAG_FOG_PASS;
    }
    let fog_only = is_fog_only_shader(shader);
    if fog_only {
        u.flags |= Q3_FLAG_FOG_ONLY;
    }

    // Give water a gentle default scroll/turbulence if the stock shader did not specify tcMod
    // (only genuinely see-through water: see `derive_pbr_hint`, #278).
    if shader.pbr_hint.is_water
        && (u.flags & Q3_FLAG_HAS_TC_TURB) == 0
        && u.tc_mod_a.x.abs() < 1e-6
        && u.tc_mod_a.y.abs() < 1e-6
    {
        u.tc_mod_a.x = 0.03;
        u.tc_mod_a.y = 0.02;
    }

    let alpha_mode = map_alpha_mode(shader);
    if matches!(alpha_mode, AlphaMode::Mask(_)) {
        u.flags |= Q3_FLAG_ALPHA_MASK;
    }
    if shader_uses_global_fog(shader) && !fog_only {
        if alpha_mode == AlphaMode::Add {
            u.flags |= Q3_FLAG_ADDITIVE_FOG;
        } else if !matches!(alpha_mode, AlphaMode::Multiply) {
            u.flags |= Q3_FLAG_GLOBAL_FOG;
        }
    }
    if has_alpha_blend_overlay_after_additive_base(shader) {
        u.flags |= Q3_FLAG_LAYER_COVERAGE;
    }
    if shader.polygon_offset {
        u.flags |= Q3_FLAG_POLYGON_OFFSET;
    }
    if (u.flags & Q3_FLAG_HAS_TC_TURB) != 0
        || u.tc_mod_a.truncate() != Vec3::ZERO
        || u.tc_mod_b.z != 1.0
        || u.tc_mod_b.w != 1.0
        || u.base_tc_matrix != Vec4::new(1.0, 0.0, 0.0, 1.0)
        || u.base_tc_offset.x != 0.0
        || u.base_tc_offset.y != 0.0
        || (u.stage_ext[0].modes.x & (Q3_EXT_TCGEN_VECTOR | Q3_EXT_TCGEN_LIGHTMAP | Q3_EXT_STRETCH))
            != 0
    {
        u.flags |= Q3_FLAG_HAS_TC_MOD;
    }

    u
}

/// For each planned layer, whether it composites after lighting (`Q3_LAYER_POST_LIGHT`).
///
/// A layer is drawn after lighting when ET draws it after the last `$lightmap` stage and its
/// blend does not commute with the lightmap multiply (additive glow, alpha-blended decals,
/// screen blends); every later layer then follows it after lighting, in declared order.
/// Additive layers of surfaces without a later `$lightmap` stay unlit glows unless an albedo
/// layer follows (e.g. `road_puddle1` blends `puddle_specular` onto `envmap_radar`, masks both
/// with the opaque road texture and modulates the composite by `$lightmap`). Destination
/// scaling layers (filters, detail) composite before lighting: the result is the same.
#[must_use]
pub fn plan_post_light_layers(shader: &ShaderDef, layers: &[&ShaderStage]) -> Vec<bool> {
    let last_lightmap_idx = shader
        .stages
        .iter()
        .rposition(|s| matches!(s.map, Some(MapSource::Lightmap)));
    let position = |stage: &ShaderStage| shader.stages.iter().position(|s| std::ptr::eq(s, stage));
    let mut post = vec![false; layers.len()];
    let mut chained = false;
    for (idx, stage) in layers.iter().enumerate() {
        let pos = position(stage);
        let after_lightmap = matches!((pos, last_lightmap_idx), (Some(p), Some(lm)) if p > lm);
        let scales_dst = stage.blend_func.is_some_and(blend_scales_destination);
        if after_lightmap && !scales_dst && stage.blend_func.is_some() {
            chained = true;
        }
        if chained {
            post[idx] = true;
            continue;
        }
        if stage.blend_func.is_some_and(BlendFunc::is_additive) {
            let followed_by_albedo = layers[idx + 1..]
                .iter()
                .any(|next| !next.blend_func.is_some_and(BlendFunc::is_additive));
            let followed_by_lightmap = matches!(
                (pos, last_lightmap_idx),
                (Some(p), Some(lm)) if p < lm
            );
            post[idx] = !followed_by_albedo && !followed_by_lightmap;
        }
    }
    post
}

/// Whether ET draws the brush fog pass over `shader` inside a localized fog volume
/// (`GeneratePermanentShader` `fogPass`: sort `<= SS_SEE_THROUGH` or `surfaceparm fog`;
/// `RB_FogPass` skips `nofog` shaders). Additive / multiplicative surfaces never carry it.
#[must_use]
pub fn receives_fog_pass(shader: &ShaderDef) -> bool {
    if shader.no_fog {
        return false;
    }
    let pass = shader.sort.as_f32() <= etgold_shader::SortKey::SEETHROUGH.as_f32()
        || shader.surface_parms.contains(SurfaceParms::FOG);
    pass && matches!(
        map_alpha_mode(shader),
        AlphaMode::Opaque | AlphaMode::Mask(_) | AlphaMode::Blend
    )
}

/// Whether `shader` is a stageless fog volume shader (`fogparms` / `surfaceparm fog` without
/// stages): ET renders nothing but the brush fog pass on its surfaces.
#[must_use]
pub fn is_fog_only_shader(shader: &ShaderDef) -> bool {
    shader.stages.is_empty()
        && !shader.no_fog
        && (shader.fog_parms.is_some() || shader.surface_parms.contains(SurfaceParms::FOG))
}

/// Whether Bevy's distance fog (ET's GL fog of `fogvars` / `CS_FOGVARS`) applies to `shader`:
/// `nofog` shaders are only fogged through stages with `fog on` (`R_FogOn` per stage in
/// `RB_IterateStagesGeneric`; `fog off` only matters on `nofog` shaders, #279).
#[must_use]
pub fn shader_uses_global_fog(shader: &ShaderDef) -> bool {
    !shader.no_fog
        || plan_stage_layers(shader)
            .base
            .is_some_and(|stage| stage.fog == Some(true))
}

/// Pipeline depth flags of `shader` ([`Q3_FLAG_DEPTH_WRITE_ON`] / `_OFF`, [`Q3_FLAG_DEPTH_EQUAL`]):
/// ET writes depth for every stage with `depthWrite` (default on without `blendFunc`), so a
/// translucent surface with an explicit `depthWrite` stage writes depth and an opaque surface
/// whose stages all blend without `depthWrite` does not. The first stage's `depthFunc` selects
/// the depth test.
#[must_use]
pub fn depth_state_flags(shader: &ShaderDef) -> u32 {
    let Some(first) = shader.stages.first() else {
        return 0;
    };
    let mut flags = 0;
    let writes_depth = shader.stages.iter().any(|s| s.depth_write);
    let translucent = matches!(
        map_alpha_mode(shader),
        AlphaMode::Blend | AlphaMode::Add | AlphaMode::Multiply | AlphaMode::Premultiplied
    );
    if translucent && writes_depth {
        flags |= Q3_FLAG_DEPTH_WRITE_ON;
    } else if !translucent && !writes_depth {
        flags |= Q3_FLAG_DEPTH_WRITE_OFF;
    }
    if first.depth_func == etgold_shader::DepthFunc::Equal {
        flags |= Q3_FLAG_DEPTH_EQUAL;
    }
    flags
}

/// Applies every settings-dependent flag ([`Q3_FLAG_ET_GAMMA_LIGHT`], [`Q3_FLAG_SDR_GRADING`]).
#[must_use]
pub fn preset_shader_flags(flags: u32, settings: &RenderSettings) -> u32 {
    with_sdr_grading(
        with_et_gamma_light(flags, settings.preset),
        settings.sdr_shader_grading(),
    )
}

/// Sets or clears [`Q3_FLAG_SDR_GRADING`].
#[must_use]
pub const fn with_sdr_grading(flags: u32, enabled: bool) -> u32 {
    if enabled {
        flags | Q3_FLAG_SDR_GRADING
    } else {
        flags & !Q3_FLAG_SDR_GRADING
    }
}

/// Sets [`Q3_FLAG_ET_GAMMA_LIGHT`] for baked-lit surfaces in the Classic preset only.
#[must_use]
pub const fn with_et_gamma_light(flags: u32, preset: VisualPreset) -> u32 {
    if (flags & Q3_FLAG_BAKED_LIGHT) != 0 && matches!(preset, VisualPreset::Classic) {
        flags | Q3_FLAG_ET_GAMMA_LIGHT
    } else {
        flags & !Q3_FLAG_ET_GAMMA_LIGHT
    }
}

/// [`Q3EnhancedMaterial`] wrapping a plain `base` [`StandardMaterial`] with a neutral extension
/// (no stages, waves, `tcMod` or lightmap: it shades exactly like `base`) plus the
/// settings-dependent flags, so unscripted model textures and flat-coloured fallbacks receive the
/// Classic preset's in-shader SDR `r_gamma` / `r_intensity` grading like every scripted surface
/// (#208; Bevy grades plain `StandardMaterial`s only in its HDR tonemapping pass).
/// [`update_q3_materials_system`] keeps the flags in sync with live preset / gamma changes.
#[must_use]
pub fn plain_q3_material(base: StandardMaterial, settings: &RenderSettings) -> Q3EnhancedMaterial {
    let mut base_flags = 0u32;
    if base.fog_enabled {
        if base.alpha_mode == AlphaMode::Add {
            base_flags |= Q3_FLAG_ADDITIVE_FOG;
        } else if !matches!(base.alpha_mode, AlphaMode::Multiply) {
            base_flags |= Q3_FLAG_GLOBAL_FOG;
        }
    }
    let params = Q3EnhancedUniform {
        runtime: Vec4::new(-1.0, 1.0, settings.water_quality(), 1.0),
        flags: preset_shader_flags(base_flags, settings),
        light_params: Vec4::new(settings.lightmap_exposure(), 0.0, 0.0, 0.0),
        exp_info: UVec4::new(0, Q3_SURF_NEUTRAL, Q3_META_IS_DYNAMIC_MODEL, 0),
        ..Default::default()
    };
    ExtendedMaterial {
        base: StandardMaterial {
            lightmap_exposure: settings.lightmap_exposure(),
            fog_enabled: false,
            ..base
        },
        extension: Q3EnhancedExtension {
            params,
            ..Default::default()
        },
    }
}

/// Classifies `shader` into a [`Q3_SURF_*`] micro-detail category (`#192`).
#[must_use]
pub fn classify_surface_category(shader: &ShaderDef) -> u32 {
    let parms = shader.surface_parms;
    let lower = shader.name.to_ascii_lowercase();
    if parms.contains(SurfaceParms::METALSTEPS)
        || lower.contains("metal")
        || lower.contains("steel")
        || lower.contains("iron")
        || lower.contains("chrome")
        || lower.contains("pipe")
        || lower.contains("tank")
        || lower.contains("weapon")
    {
        Q3_SURF_METAL
    } else if parms.contains(SurfaceParms::WOODSTEPS)
        || lower.contains("wood")
        || lower.contains("plank")
        || lower.contains("crate")
        || lower.contains("timber")
        || lower.contains("trunk")
        || lower.contains("trunck")
        || lower.contains("bark")
        || lower.contains("logs_sd")
        || lower.contains("/log_")
        || lower.ends_with("/log")
    {
        Q3_SURF_WOOD
    } else if parms.contains(SurfaceParms::GRASSSTEPS)
        || lower.contains("foliage")
        || lower.contains("leaf")
        || lower.contains("leaves")
        || lower.contains("bush")
        || lower.contains("fern")
    {
        Q3_SURF_FOLIAGE
    } else if parms.contains(SurfaceParms::CARPETSTEPS)
        || lower.contains("cloth")
        || lower.contains("fabric")
        || lower.contains("flag")
        || lower.contains("banner")
        || lower.contains("curtain")
    {
        Q3_SURF_CLOTH
    } else if parms.contains(SurfaceParms::SNOWSTEPS) || parms.contains(SurfaceParms::SLICK) {
        Q3_SURF_SNOW
    } else if parms.intersects(SurfaceParms::GRAVELSTEPS | SurfaceParms::RUBBLESTEPS)
        || lower.contains("dirt")
        || lower.contains("sand")
        || lower.contains("mud")
        || lower.contains("gravel")
        || lower.contains("terrain")
    {
        Q3_SURF_DIRT
    } else if parms.intersects(SurfaceParms::ROOFSTEPS | SurfaceParms::STONESTEPS)
        || lower.contains("brick")
        || lower.contains("concrete")
        || lower.contains("rock")
        || lower.contains("cobble")
        || lower.contains("bunker")
        || lower.contains("castle")
        || lower.contains("wall")
        || lower.contains("sandbag")
        || (lower.contains("stone") && !lower.contains("mxsnow"))
    {
        Q3_SURF_STONE
    } else if lower.contains("snow") || lower.contains("ice") {
        Q3_SURF_SNOW
    } else {
        Q3_SURF_NEUTRAL
    }
}

/// Computes custom-map-safe eligibility bitflags (`Q3_META_*`) for Visual Lab features (`#192`, `#193`, `#195`).
#[must_use]
pub fn compute_exp_meta_flags(
    shader: &ShaderDef,
    has_lightmap: bool,
    diffuse_dims: Option<(u32, u32)>,
) -> u32 {
    let mut meta = 0u32;
    let hint = shader.pbr_hint;
    let alpha_mode = map_alpha_mode(shader);
    let model = lighting_model(shader, has_lightmap);
    let cat = classify_surface_category(shader);
    let lower = shader.name.to_ascii_lowercase();

    let _ = diffuse_dims;
    let is_sign_or_decal = shader.polygon_offset
        || matches!(alpha_mode, AlphaMode::Add | AlphaMode::Multiply)
        || matches!(model, Q3LightingModel::Fullbright)
        || lower.contains("sign")
        || lower.contains("poster")
        || lower.contains("decal")
        || lower.contains("gfx/");

    let is_organic_bark = lower.contains("trunk")
        || lower.contains("trunck")
        || lower.contains("bark")
        || lower.contains("logs_sd")
        || lower.contains("/log_")
        || lower.ends_with("/log");
    let is_natural_terrain = matches!(cat, Q3_SURF_SNOW | Q3_SURF_DIRT)
        || (cat == Q3_SURF_STONE
            && (lower.contains("rock")
                || lower.contains("cliff")
                || lower.contains("mountain")
                || lower.contains("rubble")
                || lower.contains("gravel")
                || lower.contains("terrain")
                || lower.contains("stone")));
    let is_crafted_feature = cat == Q3_SURF_METAL
        || cat == Q3_SURF_CLOTH
        || cat == Q3_SURF_NEUTRAL
        || lower.contains("door")
        || lower.contains("window")
        || lower.contains("crate")
        || lower.contains("plank")
        || lower.contains("beam")
        || lower.contains("trim")
        || lower.contains("frame")
        || lower.contains("panel")
        || lower.contains("grate")
        || lower.contains("vent")
        || lower.contains("brick")
        || lower.contains("tile")
        || lower.contains("shutter");

    // #192 / #18 World-space triplanar close-up micro-detail: strictly limited to natural organic
    // surfaces (bark/trunks, rocks/cliffs, snow, dirt/terrain) where 2003 map UVs stretch heavily
    // up close. Crafted/architectural surfaces (metal doors, hinges, wood trim/beams/crates,
    // bricks, panels, cloth) rely exclusively on their HD diffuse and diffuse-derived 1K normal
    // maps so generic procedural noise never cuts across authored hinges, bolts, or planks.
    if !hint.is_water
        && !hint.is_glass
        && !shader.is_sky()
        && !is_sign_or_decal
        && !is_crafted_feature
        && (is_organic_bark || is_natural_terrain)
    {
        meta |= Q3_META_ALLOW_MICRO_DETAIL;
    }

    // #193 POM: strictly opaque, static, non-deformed, non-scrolling architectural surfaces.
    let has_tc_anim = primary_diffuse_stage(shader).is_some_and(|st| {
        st.tc_gen == TcGen::Environment
            || st.tc_mods.iter().any(|m| {
                matches!(
                    m,
                    TcMod::Scroll { .. }
                        | TcMod::Rotate(_)
                        | TcMod::Turb { .. }
                        | TcMod::Stretch(_)
                )
            })
    });
    let is_arch_cat = matches!(cat, Q3_SURF_STONE | Q3_SURF_WOOD | Q3_SURF_DIRT);
    if alpha_mode == AlphaMode::Opaque
        && !hint.is_water
        && !hint.is_glass
        && !is_sign_or_decal
        && shader.deform_vertexes.is_empty()
        && !has_tc_anim
        && is_arch_cat
    {
        meta |= Q3_META_ALLOW_POM;
    }

    // #195 Foliage sway: STRICTLY non-solid / alpha-masked / distanceCull / double-sided upright
    // foliage or banners — NEVER opaque single-sided solid brushwork (even if named "grass" or
    // "tree") and NEVER fallen ground litter lying flat on the floor (e.g. Oasis `floorpalmleaf`,
    // `floor_leaf1`, `deadbranch*`).
    let is_banner = lower.contains("flag") || lower.contains("banner") || lower.contains("curtain");
    let is_foliage_name = cat == Q3_SURF_FOLIAGE
        || lower.contains("plant")
        || lower.contains("shrub")
        || lower.contains("vine")
        || lower.contains("weed")
        || lower.contains("branch")
        || lower.contains("foliage");
    let is_ground_foliage_litter = lower.contains("floor")
        || lower.contains("ground")
        || lower.contains("fallen")
        || lower.contains("litter")
        || lower.contains("deadbranch");
    let non_solid_or_cutout = shader.distance_cull.is_some()
        || matches!(alpha_mode, AlphaMode::Mask(_) | AlphaMode::Blend)
        || shader.surface_parms.contains(SurfaceParms::NONSOLID)
        || shader.cull == CullMode::None;

    if (shader.distance_cull.is_some() || ((is_foliage_name || is_banner) && non_solid_or_cutout))
        && !is_ground_foliage_litter
        && !hint.is_water
        && !hint.is_glass
        && !shader.polygon_offset
    {
        meta |= Q3_META_ALLOW_FOLIAGE_SWAY;
    }
    if is_foliage_name || is_banner || shader.distance_cull.is_some() {
        meta |= Q3_META_ALLOW_FOLIAGE_BACKLIGHT;
    }

    let baked = matches!(
        model,
        Q3LightingModel::Lightmap | Q3LightingModel::VertexLight
    );
    if baked && hint.metallic > 0.25 {
        meta |= Q3_META_BAKED_METAL;
    }

    meta
}

/// Parameters bundled for constructing a [`Q3EnhancedMaterial`].
pub struct Q3MaterialBuildInputs<'a> {
    pub shader: &'a ShaderDef,
    pub diffuse_texture: Handle<Image>,
    pub normal_texture: Option<Handle<Image>>,
    pub roughness_texture: Option<Handle<Image>>,
    pub height_texture: Option<Handle<Image>>,
    pub diffuse_dims: Option<(u32, u32)>,
    pub has_lightmap: bool,
    pub settings: &'a RenderSettings,
    /// Initial textures of the composited stage layers (see [`plan_stage_layers`]).
    pub layer_textures: [Option<Handle<Image>>; Q3_MAX_STAGE_LAYERS],
}

/// Optional authored PBR sidecar inputs layered onto [`Q3MaterialBuildInputs`] (`#14`).
#[derive(Default, Clone)]
pub struct Q3PbrSidecarInputs {
    /// Indirect ambient occlusion map (`_ao` or `_orm` R-channel) bound to
    /// [`StandardMaterial::occlusion_texture`] (applied to indirect/IBL light only).
    pub occlusion_texture: Option<Handle<Image>>,
    /// `true` when an authored `_m` or `_orm` sidecar supplies the metallic channel so
    /// heuristic-dielectric `pbr_hint.metallic == 0.0` never zeroes out painted bare metal.
    pub has_authored_metallic_map: bool,
}

/// `true` when Bevy draws a surface of `shader` unlit (`StandardMaterial::unlit`): fullbright
/// and vertex-lit stages and framebuffer multipliers. Unlit materials never sample their
/// normal / metallic-roughness maps, so none are generated for them (#204).
#[must_use]
pub fn material_is_unlit(shader: &ShaderDef, has_lightmap: bool) -> bool {
    is_fog_only_shader(shader)
        || matches!(
            lighting_model(shader, has_lightmap),
            Q3LightingModel::Fullbright | Q3LightingModel::VertexLight
        )
        || is_multiplicative_surface(shader)
}

/// Final `(perceptual_roughness, metallic)` scalars of a [`Q3EnhancedMaterial`] for `shader`,
/// with (`roughness_textured`) or without a metallic-roughness map.
///
/// When `has_authored_metallic_map` is `true` (an authored `_m` or `_orm` sidecar supplies the
/// glTF metallic channel), the pre-damping metallic scalar is forced to `1.0` regardless of
/// `shader.pbr_hint.metallic` so bare metal rivets/hinges on heuristic-dielectric textures are
/// never zeroed out (`#14`). `VisualPreset::Classic` always forces `metallic = 0.0`.
#[must_use]
pub fn standard_pbr_scalars(
    shader: &ShaderDef,
    has_lightmap: bool,
    settings: &RenderSettings,
    roughness_textured: bool,
    has_authored_metallic_map: bool,
) -> (f32, f32) {
    let hint = shader.pbr_hint;
    // When a roughness/metallic texture is attached, Bevy multiplies scalar * texel.
    // Set scalar roughness/metallic to 1.0 when the map already bakes them,
    // or use the direct hint values when no roughness map is present.
    let (perceptual_roughness, metallic) = if roughness_textured {
        (
            1.0,
            if has_authored_metallic_map || hint.metallic > 0.01 {
                1.0
            } else {
                0.0
            },
        )
    } else {
        (
            hint.roughness.clamp(0.089, 1.0),
            hint.metallic.clamp(0.0, 1.0),
        )
    };

    // Classic reproduces ET's `texture * light` exactly: PBR hints would darken lightmapped
    // "metal" surfaces (Bevy scales lightmap diffuse by `1 - metallic`) and add sun specular.
    // Issue #10: ET Gold restores full authored/hinted `metallic` values (`0.8–1.0` on bare
    // metal, `0.0` on painted armor / stone / wood / dirt) paired with HDR Sky IBL + interior
    // reflection bounce.
    if settings.preset == VisualPreset::Classic {
        return (perceptual_roughness, 0.0);
    }
    let _ = has_lightmap;
    (perceptual_roughness, metallic)
}

/// Assemble a complete [`Q3EnhancedMaterial`] combining Bevy [`StandardMaterial`] PBR properties
/// derived from [`etgold_shader::PbrSurfaceHint`] with [`Q3EnhancedExtension`].
#[must_use]
pub fn build_q3_enhanced_material(inputs: Q3MaterialBuildInputs<'_>) -> Q3EnhancedMaterial {
    build_q3_enhanced_material_with_pbr(inputs, Q3PbrSidecarInputs::default())
}

/// [`build_q3_enhanced_material`] with optional authored PBR sidecar metadata (`_ao`/`_orm`
/// indirect occlusion and authored `_m`/`_orm` metallic scalar gating, `#14`).
#[must_use]
pub fn build_q3_enhanced_material_with_pbr(
    inputs: Q3MaterialBuildInputs<'_>,
    pbr_sidecars: Q3PbrSidecarInputs,
) -> Q3EnhancedMaterial {
    let hint = inputs.shader.pbr_hint;
    // Camera-facing autosprite quads may present either winding to the camera.
    let (cull_mode, double_sided) = if has_autosprite(&inputs.shader.deform_vertexes) {
        map_cull_mode(CullMode::None)
    } else {
        map_cull_mode(inputs.shader.cull)
    };
    // ET draws vertex-lit surfaces as `texture * vertex light` only: no dynamic sun / ambient
    // (which washed foliage out to white), so they are composited unlit in the shader just
    // like fullbright stages. Framebuffer multipliers (filters) are never lit either.
    let unlit = material_is_unlit(inputs.shader, inputs.has_lightmap);
    let alpha_mode = map_alpha_mode(inputs.shader);
    let depth_bias = depth_bias_from_shader(inputs.shader);

    let base_color = if hint.is_water {
        Color::srgba(0.85, 0.95, 1.0, 0.72)
    } else if hint.is_glass {
        Color::srgba(0.92, 0.96, 1.0, 0.38)
    } else {
        Color::WHITE
    };

    // `q3map_surfacelight` only feeds the light compiler in ET; Classic shows no extra glow
    // (stage-level glow is still composited from the shader's own additive stages).
    // Calibrated (#4) so only genuinely hot bulbs/flames softly cross the bloom threshold.
    let (emissive, emissive_texture) =
        if hint.is_emissive && inputs.settings.preset != VisualPreset::Classic {
            let strength = inputs
                .shader
                .surface_light
                .map(|v| (v / 350.0).clamp(0.45, 2.2))
                .unwrap_or(1.15);
            (
                LinearRgba::rgb(strength, strength * 0.92, strength * 0.80),
                Some(inputs.diffuse_texture.clone()),
            )
        } else {
            (LinearRgba::BLACK, None)
        };

    let (perceptual_roughness, metallic) = standard_pbr_scalars(
        inputs.shader,
        inputs.has_lightmap,
        inputs.settings,
        inputs.roughness_texture.is_some(),
        pbr_sidecars.has_authored_metallic_map,
    );
    let classic = inputs.settings.preset == VisualPreset::Classic;
    let (reflectance, metallic_roughness_texture, occlusion_texture) = if classic {
        (0.0, None, None)
    } else {
        (
            hint.reflectance.clamp(0.0, 1.0),
            inputs.roughness_texture,
            pbr_sidecars.occlusion_texture,
        )
    };

    // Stageless fog shaders only carry the brush fog pass (`q3_enhanced.wgsl` outputs the fog
    // colour / alpha); the surface itself is transparent.
    let fog_only = is_fog_only_shader(inputs.shader);
    let base_color = if fog_only {
        Color::srgba(1.0, 1.0, 1.0, 0.0)
    } else {
        base_color
    };
    let water_transmission = if hint.is_water
        && alpha_mode == AlphaMode::Blend
        && inputs.settings.water_quality() > 0.05
    {
        1.0
    } else {
        0.0
    };
    let base = StandardMaterial {
        base_color,
        base_color_texture: Some(inputs.diffuse_texture),
        emissive,
        emissive_texture,
        perceptual_roughness,
        metallic,
        metallic_roughness_texture,
        occlusion_texture,
        reflectance,
        specular_transmission: water_transmission,
        normal_map_texture: inputs.normal_texture,
        cull_mode,
        double_sided,
        alpha_mode,
        depth_bias,
        lightmap_exposure: inputs.settings.lightmap_exposure(),
        // Keep Bevy's linear radial `DistanceFog` disabled on `Q3EnhancedMaterial` so
        // `main_pass_post_lighting_processing` never double-fogs; `q3_enhanced.wgsl` blends
        // global fog in display (sRGB gamma) space with view-forward Z depth via
        // `Q3_FLAG_GLOBAL_FOG` (and black attenuation on additive stages via
        // `Q3_FLAG_ADDITIVE_FOG`, #1).
        fog_enabled: false,
        unlit,
        ..default()
    };

    let [layer0_texture, layer1_texture, layer2_texture] = inputs.layer_textures;
    let mut params = extract_q3_uniform(inputs.shader, inputs.has_lightmap, inputs.settings);
    params.exp_info.y = classify_surface_category(inputs.shader);
    let mut meta = compute_exp_meta_flags(inputs.shader, inputs.has_lightmap, inputs.diffuse_dims);
    if pbr_sidecars.has_authored_metallic_map
        && matches!(
            lighting_model(inputs.shader, inputs.has_lightmap),
            Q3LightingModel::Lightmap | Q3LightingModel::VertexLight
        )
    {
        meta |= Q3_META_BAKED_METAL;
    }
    params.exp_info.z = meta;
    params.exp_lg_directed.w = hint.metallic.clamp(0.0, 1.0);
    let extension = Q3EnhancedExtension {
        params,
        layer0_texture,
        layer1_texture,
        layer2_texture,
        ceiling_texture: None,
        deluxemap_texture: None,
        height_texture: inputs.height_texture,
    };

    ExtendedMaterial { base, extension }
}

/// Attaches (or clears) a baked directional deluxemap atlas page on `material` (Issue #9).
///
/// Sets [`Q3_DELUXE_ACTIVE`] in `extension.params.exp_info.w` only when `deluxemap` is `Some`,
/// the material is PBR-lit (`!base.unlit`), lightmapped (`Q3_FLAG_HAS_LIGHTMAP`), and not
/// water, glass, fullbright, or vertex-lit. `VisualPreset::Classic` disables deluxemap shading in
/// `q3_enhanced.wgsl` via [`Q3_FLAG_ET_GAMMA_LIGHT`], so live preset toggles work without
/// rebuilding materials.
pub fn attach_deluxemap(material: &mut Q3EnhancedMaterial, deluxemap: Option<Handle<Image>>) {
    let flags = material.extension.params.flags;
    let eligible = !material.base.unlit
        && (flags
            & (Q3_FLAG_HAS_LIGHTMAP
                | Q3_FLAG_IS_WATER
                | Q3_FLAG_IS_GLASS
                | Q3_FLAG_FULLBRIGHT
                | Q3_FLAG_VERTEX_LIGHT))
            == Q3_FLAG_HAS_LIGHTMAP;
    if eligible && let Some(handle) = deluxemap {
        material.extension.deluxemap_texture = Some(handle);
        material.extension.params.exp_info.w |= Q3_DELUXE_ACTIVE;
    } else {
        material.extension.deluxemap_texture = None;
        material.extension.params.exp_info.w &= !Q3_DELUXE_ACTIVE;
    }
}

/// CPU-side animation state of one stage (`rgbGen`/`alphaGen` waves, `animMap` frames, and
/// `videoMap` RoQ streaming).
#[derive(Debug, Clone, Default)]
pub struct Q3StageAnimation {
    /// Stage colour generator (re-evaluated per frame when it is a wave).
    pub rgb_gen: RgbGen,
    /// Stage alpha generator (re-evaluated per frame when it is a wave).
    pub alpha_gen: AlphaGen,
    /// `animMap` frequency in frames per second.
    pub anim_frequency: f32,
    /// `animMap` frame textures (empty or a single entry for static stages).
    pub anim_frames: Vec<Handle<Image>>,
    /// Currently bound `animMap` frame.
    pub current_frame: usize,
    /// Streaming RoQ video path for `videoMap` stages, if any.
    pub video_map: Option<String>,
}

impl Q3StageAnimation {
    /// Builds the animation state of `stage` with its loaded `animMap` frame textures.
    #[must_use]
    pub fn new(stage: &ShaderStage, anim_frames: Vec<Handle<Image>>) -> Self {
        let anim_frequency = match &stage.map {
            Some(MapSource::AnimMap { frequency, .. })
                if frequency.is_finite() && *frequency > 0.0 =>
            {
                frequency.min(MAX_ANIM_MAP_FREQ)
            }
            _ => 0.0,
        };
        let video_map = match &stage.map {
            Some(MapSource::VideoMap(path)) => Some(path.clone()),
            _ => None,
        };
        Self {
            rgb_gen: stage.rgb_gen,
            alpha_gen: stage.alpha_gen,
            anim_frequency,
            anim_frames,
            current_frame: 0,
            video_map,
        }
    }

    /// Returns `true` if this stage needs CPU work over time (`animMap` frame flips, `videoMap`
    /// streaming, or `noise` waves). Other waves run on the GPU (`Q3_GPU_WAVES`) and never
    /// mutate the material asset (#203).
    #[must_use]
    pub fn is_animated(&self) -> bool {
        self.has_cpu_wave() || self.has_anim_map() || self.video_map.is_some()
    }

    /// Returns `true` if this stage has a wave `rgbGen` or `alphaGen` (GPU- or CPU-evaluated).
    #[must_use]
    pub fn has_wave(&self) -> bool {
        matches!(self.rgb_gen, RgbGen::Wave(_)) || matches!(self.alpha_gen, AlphaGen::Wave(_))
    }

    /// Returns `true` if this stage has a wave the GPU cannot evaluate (`noise`), which
    /// [`update_q3_materials_system`] refreshes on the CPU.
    #[must_use]
    pub fn has_cpu_wave(&self) -> bool {
        matches!(self.rgb_gen, RgbGen::Wave(w) if is_cpu_wave(&w))
            || matches!(self.alpha_gen, AlphaGen::Wave(w) if is_cpu_wave(&w))
    }

    /// Returns `true` if this stage cycles multiple `animMap` frames at a positive finite rate.
    #[must_use]
    pub fn has_anim_map(&self) -> bool {
        self.anim_frames.len() > 1 && self.anim_frequency.is_finite() && self.anim_frequency > 0.0
    }

    /// Returns `true` if this stage streams from a `videoMap` RoQ asset.
    #[must_use]
    pub fn has_video_map(&self) -> bool {
        self.video_map.is_some()
    }

    /// Frame index that should be bound at `time_sec`.
    #[must_use]
    pub fn frame_at(&self, time_sec: f32) -> usize {
        self.frame_at_f64(f64::from(time_sec))
    }

    /// Full-precision `f64` frame index at `time_sec` (drift-free over multi-hour matches, #376).
    #[must_use]
    pub fn frame_at_f64(&self, time_sec: f64) -> usize {
        anim_map_frame_f64(time_sec, self.anim_frequency, self.anim_frames.len())
    }

    fn color_mod(&self, time_sec: f32) -> Vec4 {
        material_gen_color_mod(self.rgb_gen, self.alpha_gen, time_sec)
    }
}

/// CPU-side animation state of one [`Q3EnhancedMaterial`].
#[derive(Debug, Clone, Default)]
pub struct Q3MaterialAnimation {
    /// Base stage (bound to `StandardMaterial::base_color_texture`).
    pub base: Q3StageAnimation,
    /// Composited layers, aligned with [`Q3EnhancedUniform::layers`].
    pub layers: Vec<Q3StageAnimation>,
}

impl Q3MaterialAnimation {
    /// Returns `true` if any stage changes over time.
    #[must_use]
    pub fn is_animated(&self) -> bool {
        self.base.is_animated() || self.layers.iter().any(Q3StageAnimation::is_animated)
    }
}

/// Registry of animated materials (waves / `animMap`) updated by [`update_q3_materials_system`],
/// plus the `deformVertexes` state of shared model meshes (#283) evaluated by
/// [`super::bsp_loader::update_q3_deforms_system`].
#[derive(Resource, Debug, Default)]
pub struct Q3MaterialAnimations {
    /// Animation state keyed by material asset.
    pub entries: HashMap<AssetId<Q3EnhancedMaterial>, Q3MaterialAnimation>,
    /// CPU deform state of `.md3` / `.mdc` model meshes, keyed by mesh asset (entries of
    /// dropped meshes are pruned by the deform system; kept across [`Self::clear`] because
    /// model meshes are cached across maps).
    pub model_deforms: HashMap<AssetId<Mesh>, super::bsp_loader::Q3ModelDeform>,
}

impl Q3MaterialAnimations {
    /// Registers the deform state of a model surface mesh.
    pub fn register_model_deform(
        &mut self,
        mesh: &Handle<Mesh>,
        surface: super::bsp_loader::Q3DeformedSurface,
    ) {
        self.model_deforms
            .insert(mesh.id(), super::bsp_loader::Q3ModelDeform::new(surface));
    }

    /// Registers `animation` for `material` if it actually animates.
    pub fn register(
        &mut self,
        material: &Handle<Q3EnhancedMaterial>,
        animation: Q3MaterialAnimation,
    ) {
        if animation.is_animated() {
            self.entries.insert(material.id(), animation);
        }
    }

    /// Clones any registered animation state from `from` to `to` (for per-instance model materials).
    pub fn clone_entry(
        &mut self,
        from: &Handle<Q3EnhancedMaterial>,
        to: &Handle<Q3EnhancedMaterial>,
    ) {
        if let Some(anim) = self.entries.get(&from.id()).cloned() {
            self.entries.insert(to.id(), anim);
        }
    }

    /// Drops all registered animations (map change).
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

/// Returns `true` if a [`Q3EnhancedMaterial`] receives per-instance BSP lightgrid lighting (not
/// unlit, additive, fullbright or emissive). Mirrors `ModelMaterial::receives_lightgrid`.
#[must_use]
pub fn q3_receives_lightgrid(material: &Q3EnhancedMaterial) -> bool {
    !material.base.unlit
        && material.base.alpha_mode != AlphaMode::Add
        && (material.extension.params.flags & (Q3_FLAG_FULLBRIGHT | Q3_FLAG_IS_EMISSIVE)) == 0
}

/// Returns `true` if a [`StandardMaterial`] receives per-instance BSP lightgrid lighting.
#[must_use]
pub fn standard_receives_lightgrid(material: &StandardMaterial) -> bool {
    !material.unlit && material.alpha_mode != AlphaMode::Add
}

/// Quantized BSP lightgrid sample shared by every dynamic model instance standing in the same
/// lightgrid bucket (#206), so identical models keep identical material handles and batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LightgridVariantKey {
    /// Flat lightgrid tint: 5-bit sRGB per channel (`lighting::quantize_lightgrid_color`).
    Flat([u8; 3]),
    /// Directional BSP lightgrid irradiance (#189, #12): ambient / directed linear colour in
    /// `1/20` steps, incoming Bevy-space direction in `1/8` steps, and optional 3D spatial
    /// irradiance gradient for smooth lighting across large dynamic model hulls.
    Directional {
        /// Quantized linear ambient colour.
        ambient: [u16; 3],
        /// Quantized linear directed colour.
        directed: [u16; 3],
        /// Quantized normalized direction.
        dir: [i8; 3],
        /// Quantized Bevy-space 3D relative irradiance gradient (`-8..=8`, `#12`).
        grad: [i8; 3],
        /// Maximum hull offset clamp radius in 16-unit steps (`0` = disabled for viewmodels and
        /// merged static batches, `8` = 128 Quake units for dynamic models / large props).
        hull_radius_16: u8,
    },
}

impl LightgridVariantKey {
    /// Quantization steps for linear ambient/directed colours (`1/20` step: `<= 0.025` max error
    /// while letting moving characters and props reuse cached bindless material slots instead of
    /// thrashing Vulkan descriptor sets every frame).
    const LINEAR_STEPS: f32 = 20.0;
    /// Quantization steps per axis for incoming light direction (`1/8` step: `~7°` resolution).
    const DIR_STEPS: f32 = 8.0;
    /// Quantization steps per axis for 3D hull irradiance gradient (`-8..=8`).
    const GRAD_STEPS: f32 = 8.0;
    /// Maximum relative irradiance gradient magnitude per Quake unit (`#12`).
    pub const MAX_GRADIENT: f32 = 0.012;

    /// Flat-tint key for a lightgrid `tint`.
    #[must_use]
    pub fn flat(tint: Color) -> Self {
        Self::Flat(super::lighting::quantize_lightgrid_color(tint))
    }

    /// Directional key for a lightgrid sample `(ambient, directed, dir_bevy)` without spatial
    /// hull gradient (used for first-person viewmodels and merged multi-instance static batches).
    #[must_use]
    pub fn directional(ambient: Vec3, directed: Vec3, dir_bevy: Vec3) -> Self {
        Self::directional_with_gradient(ambient, directed, dir_bevy, Vec3::ZERO, 0.0)
    }

    /// Directional irradiance-volume key including a Bevy-space 3D relative irradiance gradient
    /// `grad_bevy` and `hull_radius` (Quake units) for smooth spatial lighting across large
    /// dynamic models (vehicles, radar dishes, cranes, constructibles, characters, `#12`).
    #[must_use]
    pub fn directional_with_gradient(
        ambient: Vec3,
        directed: Vec3,
        dir_bevy: Vec3,
        grad_bevy: Vec3,
        hull_radius: f32,
    ) -> Self {
        let lin = |v: Vec3| {
            v.to_array().map(|c| {
                let c = if c.is_finite() { c.max(0.0) } else { 0.0 };
                (c * Self::LINEAR_STEPS).round().min(f32::from(u16::MAX)) as u16
            })
        };
        let dir = dir_bevy.normalize_or(Vec3::Y);
        let hull_radius_16 = if hull_radius.is_finite() && hull_radius > 0.5 {
            (hull_radius / 16.0).round().clamp(1.0, 24.0) as u8
        } else {
            0
        };
        let grad = if hull_radius_16 > 0 {
            grad_bevy.to_array().map(|g| {
                let g = if g.is_finite() {
                    g.clamp(-Self::MAX_GRADIENT, Self::MAX_GRADIENT)
                } else {
                    0.0
                };
                ((g / Self::MAX_GRADIENT) * Self::GRAD_STEPS)
                    .round()
                    .clamp(-Self::GRAD_STEPS, Self::GRAD_STEPS) as i8
            })
        } else {
            [0; 3]
        };
        let hull_radius_16 = if grad == [0; 3] { 0 } else { hull_radius_16 };
        Self::Directional {
            ambient: lin(ambient),
            directed: lin(directed),
            dir: dir.to_array().map(|c| {
                (c * Self::DIR_STEPS)
                    .round()
                    .clamp(-Self::DIR_STEPS, Self::DIR_STEPS) as i8
            }),
            grad,
            hull_radius_16,
        }
    }

    /// De-quantized flat tint (bucket centre), or `None` for directional keys.
    #[must_use]
    pub fn flat_tint(self) -> Option<Color> {
        match self {
            Self::Flat(q) => Some(Color::srgb(
                f32::from(q[0]) / 31.0,
                f32::from(q[1]) / 31.0,
                f32::from(q[2]) / 31.0,
            )),
            Self::Directional { .. } => None,
        }
    }

    /// De-quantized `(ambient, directed, dir_bevy)`, or `None` for flat keys.
    #[must_use]
    pub fn directional_sample(self) -> Option<(Vec3, Vec3, Vec3)> {
        match self {
            Self::Flat(_) => None,
            Self::Directional {
                ambient,
                directed,
                dir,
                ..
            } => {
                let lin =
                    |v: [u16; 3]| Vec3::from_array(v.map(|c| f32::from(c) / Self::LINEAR_STEPS));
                let d = Vec3::from_array(dir.map(|c| f32::from(c) / Self::DIR_STEPS))
                    .normalize_or(Vec3::Y);
                Some((lin(ambient), lin(directed), d))
            }
        }
    }

    /// De-quantized `(gradient_bevy, hull_radius)` for directional keys, or `None` for flat keys.
    #[must_use]
    pub fn directional_gradient(self) -> Option<(Vec3, f32)> {
        match self {
            Self::Flat(_) => None,
            Self::Directional {
                grad,
                hull_radius_16,
                ..
            } => {
                let g = Vec3::from_array(
                    grad.map(|c| (f32::from(c) / Self::GRAD_STEPS) * Self::MAX_GRADIENT),
                );
                Some((g, f32::from(hull_radius_16) * 16.0))
            }
        }
    }

    /// Applies this lightgrid sample to a [`Q3EnhancedMaterial`] whose untinted albedo is
    /// `base_tint` (same uniforms as the per-entity path in `lighting.rs`).
    pub fn apply_q3(self, material: &mut Q3EnhancedMaterial, base_tint: Color) {
        let params = &mut material.extension.params;
        if let Some((amb, dir_col, dir_bevy)) = self.directional_sample() {
            let (grad, hull_radius) = self.directional_gradient().unwrap_or((Vec3::ZERO, 0.0));
            material.base.base_color = base_tint;
            params.exp_info.x |= Q3_EXP_DIR_LIGHTGRID;
            params.exp_lg_ambient = Vec4::new(amb.x, amb.y, amb.z, 1.0);
            params.exp_lg_directed =
                Vec4::new(dir_col.x, dir_col.y, dir_col.z, params.exp_lg_directed.w);
            params.exp_lg_dir = Vec4::new(dir_bevy.x, dir_bevy.y, dir_bevy.z, 0.0);
            params.exp_lg_grad = Vec4::new(grad.x, grad.y, grad.z, hull_radius);
        } else if let Some(tint) = self.flat_tint() {
            params.exp_info.x &= !Q3_EXP_DIR_LIGHTGRID;
            // Flat tint as the local-brightness hint of the Visual Lab IBL weight (#188, read
            // only behind `Q3_EXP_IBL`): `a = Q3_LG_FLAT_HINT` never enables directional shading.
            let lin = tint.to_linear();
            params.exp_lg_ambient = Vec4::new(lin.red, lin.green, lin.blue, Q3_LG_FLAT_HINT);
            params.exp_lg_grad = Vec4::ZERO;
            material.base.base_color = super::lighting::multiply_srgb_colors(base_tint, tint);
        }
    }

    /// Applies this lightgrid sample to a [`StandardMaterial`] (flat tint only; directional
    /// shading is a [`Q3EnhancedMaterial`] feature).
    pub fn apply_standard(self, material: &mut StandardMaterial, base_tint: Color) {
        let tint = self.flat_tint().unwrap_or(Color::WHITE);
        material.base_color = super::lighting::multiply_srgb_colors(base_tint, tint);
    }
}

/// Shared dynamic-model material cache (#206).
///
/// - *Templates*: one material per model surface shader, shared across every model, LOD and
///   instance (`model_material_q3`, `md3_parts_q3`, `misc_gamemodel` LODs).
/// - *Lightgrid variants*: one clone per `(template, LightgridVariantKey)`, shared by every
///   instance standing in the same lightgrid bucket, so identical models keep identical
///   material handles (GPU batching) and bucket changes swap handles instead of mutating and
///   re-uploading per-entity materials. Unlit / additive / fullbright / emissive templates are
///   returned as-is.
/// - A single missing-model placeholder `(mesh, material)`.
///
/// Call [`Self::clear`] on map change and [`Self::prune_unused_variants`] periodically.
#[derive(Resource, Debug, Default)]
pub struct ModelMaterialCache {
    q3_templates: HashMap<String, Handle<Q3EnhancedMaterial>>,
    standard_templates: HashMap<String, Handle<StandardMaterial>>,
    q3_variants:
        HashMap<(AssetId<Q3EnhancedMaterial>, LightgridVariantKey), Handle<Q3EnhancedMaterial>>,
    standard_variants:
        HashMap<(AssetId<StandardMaterial>, LightgridVariantKey), Handle<StandardMaterial>>,
    placeholder: Option<(Handle<Mesh>, Handle<StandardMaterial>)>,
    /// Reverse index of [`Self::q3_templates`] / [`Self::q3_variants`]: the template key
    /// (shader name) and, for variants, the lightgrid key of every cached material (#286
    /// `remapShader` on model surfaces).
    q3_sources: HashMap<AssetId<Q3EnhancedMaterial>, (String, Option<LightgridVariantKey>)>,
    /// Next variant-count threshold that triggers an immediate [`Self::prune_unused_variants`]
    /// pass (floored at [`Self::VARIANT_SOFT_LIMIT`]). Prevents unbounded bind-group accumulation
    /// during long matches while avoiding repeated scans when active variants genuinely exceed
    /// the soft limit.
    prune_threshold: usize,
}

impl ModelMaterialCache {
    /// Soft ceiling on cached lightgrid variants before an immediate prune is triggered (#344).
    pub const VARIANT_SOFT_LIMIT: usize = 512;

    fn effective_prune_threshold(&self) -> usize {
        self.prune_threshold.max(Self::VARIANT_SOFT_LIMIT)
    }

    fn maybe_prune_before_insert(&mut self) {
        if self.variant_count() >= self.effective_prune_threshold() {
            self.prune_unused_variants();
        }
    }

    /// Normalized cache key of a model surface shader / texture name.
    #[must_use]
    pub fn template_key(name: &str) -> String {
        name.trim().replace('\\', "/").to_ascii_lowercase()
    }

    /// Cached [`Q3EnhancedMaterial`] template for shader `name`.
    #[must_use]
    pub fn q3_template(&self, name: &str) -> Option<Handle<Q3EnhancedMaterial>> {
        self.q3_templates.get(&Self::template_key(name)).cloned()
    }

    /// Stores the [`Q3EnhancedMaterial`] template for shader `name`.
    pub fn insert_q3_template(&mut self, name: &str, handle: Handle<Q3EnhancedMaterial>) {
        let key = Self::template_key(name);
        self.q3_sources.insert(handle.id(), (key.clone(), None));
        self.q3_templates.insert(key, handle);
    }

    /// Template key (shader name) and lightgrid variant key of a cached model material, if
    /// `id` is a [`Self::insert_q3_template`] template or one of its lightgrid variants.
    #[must_use]
    pub fn q3_source(
        &self,
        id: AssetId<Q3EnhancedMaterial>,
    ) -> Option<(&str, Option<LightgridVariantKey>)> {
        self.q3_sources
            .get(&id)
            .map(|(name, key)| (name.as_str(), *key))
    }

    /// Cached [`StandardMaterial`] template for (unscripted) texture `name`.
    #[must_use]
    pub fn standard_template(&self, name: &str) -> Option<Handle<StandardMaterial>> {
        self.standard_templates
            .get(&Self::template_key(name))
            .cloned()
    }

    /// Stores the [`StandardMaterial`] template for texture `name`.
    pub fn insert_standard_template(&mut self, name: &str, handle: Handle<StandardMaterial>) {
        self.standard_templates
            .insert(Self::template_key(name), handle);
    }

    /// Shared lightgrid variant of `template` for `key` (created on first use). Templates that
    /// do not receive lightgrid lighting (or whose asset is gone) are returned unchanged.
    pub fn q3_variant(
        &mut self,
        template: &Handle<Q3EnhancedMaterial>,
        key: LightgridVariantKey,
        materials: &mut Assets<Q3EnhancedMaterial>,
        animations: &mut Q3MaterialAnimations,
    ) -> Handle<Q3EnhancedMaterial> {
        let cache_key = (template.id(), key);
        if let Some(handle) = self.q3_variants.get(&cache_key) {
            return handle.clone();
        }
        let Some(source) = materials.get(template) else {
            return template.clone();
        };
        if !q3_receives_lightgrid(source) {
            return template.clone();
        }
        self.maybe_prune_before_insert();
        let mut variant = source.clone();
        let base_tint = source.base.base_color;
        key.apply_q3(&mut variant, base_tint);
        let handle = materials.add(variant);
        animations.clone_entry(template, &handle);
        if let Some((name, _)) = self.q3_sources.get(&template.id()) {
            let name = name.clone();
            self.q3_sources.insert(handle.id(), (name, Some(key)));
        }
        self.q3_variants.insert(cache_key, handle.clone());
        handle
    }

    /// Shared lightgrid variant of a [`StandardMaterial`] `template` for `key`.
    pub fn standard_variant(
        &mut self,
        template: &Handle<StandardMaterial>,
        key: LightgridVariantKey,
        materials: &mut Assets<StandardMaterial>,
    ) -> Handle<StandardMaterial> {
        let cache_key = (template.id(), key);
        if let Some(handle) = self.standard_variants.get(&cache_key) {
            return handle.clone();
        }
        let Some(source) = materials.get(template) else {
            return template.clone();
        };
        if !standard_receives_lightgrid(source) {
            return template.clone();
        }
        self.maybe_prune_before_insert();
        let mut variant = source.clone();
        let base_tint = source.base_color;
        key.apply_standard(&mut variant, base_tint);
        let handle = materials.add(variant);
        self.standard_variants.insert(cache_key, handle.clone());
        handle
    }

    /// Shared debug placeholder (small magenta unlit cube) for models that failed to load.
    pub fn placeholder(
        &mut self,
        meshes: &mut Assets<Mesh>,
        materials: &mut Assets<StandardMaterial>,
    ) -> (Handle<Mesh>, Handle<StandardMaterial>) {
        self.placeholder
            .get_or_insert_with(|| {
                (
                    meshes.add(Cuboid::new(8.0, 8.0, 8.0)),
                    materials.add(StandardMaterial {
                        base_color: Color::srgb(1.0, 0.0, 1.0),
                        unlit: true,
                        ..default()
                    }),
                )
            })
            .clone()
    }

    /// Number of cached templates (Q3 + standard).
    #[must_use]
    pub fn template_count(&self) -> usize {
        self.q3_templates.len() + self.standard_templates.len()
    }

    /// Number of cached lightgrid variants (Q3 + standard).
    #[must_use]
    pub fn variant_count(&self) -> usize {
        self.q3_variants.len() + self.standard_variants.len()
    }

    /// Drops lightgrid variants no entity references any more (the cache holds the only
    /// strong handle), letting Bevy free the material assets.
    pub fn prune_unused_variants(&mut self) {
        fn in_use<A: Asset>(handle: &Handle<A>) -> bool {
            match handle {
                Handle::Strong(arc) => Arc::strong_count(arc) > 1,
                Handle::Uuid(..) => true,
            }
        }
        self.q3_variants.retain(|_, h| in_use(h));
        self.standard_variants.retain(|_, h| in_use(h));
        let live: std::collections::HashSet<AssetId<Q3EnhancedMaterial>> = self
            .q3_templates
            .values()
            .chain(self.q3_variants.values())
            .map(Handle::id)
            .collect();
        self.q3_sources.retain(|id, _| live.contains(id));
        self.prune_threshold =
            (self.variant_count() + Self::VARIANT_SOFT_LIMIT / 2).max(Self::VARIANT_SOFT_LIMIT);
    }

    /// Drops every cached handle (map change / disconnect).
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Saved original albedo state of a [`Q3EnhancedMaterial`] while `r_lightmap 1` is active.
#[derive(Debug, Clone)]
struct SavedLightmapAlbedo {
    base_color: Color,
    base_color_texture: Option<Handle<Image>>,
    layer_modes_z: [u32; Q3_MAX_STAGE_LAYERS],
}

/// Runtime state for `r_lightmap` (lightmap-only debug rendering, Issue #124).
#[derive(Resource, Debug, Default)]
pub struct LightmapDebugState {
    /// Whether lightmap-only mode is currently applied to world materials.
    pub active: bool,
    saved: HashMap<AssetId<Q3EnhancedMaterial>, SavedLightmapAlbedo>,
}

/// Applies or restores `r_lightmap` lightmap-only rendering across all baked-lit
/// [`Q3EnhancedMaterial`] assets.
pub fn apply_lightmap_debug_mode(
    enabled: bool,
    state: &mut LightmapDebugState,
    materials: &mut Assets<Q3EnhancedMaterial>,
) {
    if enabled {
        // Prune handles that were removed on map switch.
        state.saved.retain(|id, _| materials.get(*id).is_some());

        let ids: Vec<AssetId<Q3EnhancedMaterial>> = materials
            .iter()
            .filter(|(id, mat)| {
                !state.saved.contains_key(id)
                    && (mat.extension.params.flags
                        & (Q3_FLAG_HAS_LIGHTMAP | Q3_FLAG_VERTEX_LIGHT | Q3_FLAG_BAKED_LIGHT))
                        != 0
            })
            .map(|(id, _)| id)
            .collect();

        for id in ids {
            let Some(mut mat) = materials.get_mut(id) else {
                continue;
            };
            state.saved.insert(
                id,
                SavedLightmapAlbedo {
                    base_color: mat.base.base_color,
                    base_color_texture: mat.base.base_color_texture.clone(),
                    layer_modes_z: [
                        mat.extension.params.layers[0].modes.z,
                        mat.extension.params.layers[1].modes.z,
                        mat.extension.params.layers[2].modes.z,
                    ],
                },
            );
            if mat.base.base_color_texture.is_some() {
                mat.base.base_color_texture = None;
            }
            if mat.base.base_color != Color::WHITE {
                mat.base.base_color = Color::WHITE;
            }
            for layer in &mut mat.extension.params.layers {
                layer.modes.z &= !Q3_LAYER_ACTIVE;
            }
        }
        state.active = true;
    } else if state.active || !state.saved.is_empty() {
        for (id, saved) in state.saved.drain() {
            if let Some(mut mat) = materials.get_mut(id) {
                mat.base.base_color = saved.base_color;
                mat.base.base_color_texture = saved.base_color_texture;
                for (layer, orig_z) in mat
                    .extension
                    .params
                    .layers
                    .iter_mut()
                    .zip(saved.layer_modes_z)
                {
                    layer.modes.z = orig_z;
                }
            }
        }
        state.active = false;
    }
}

/// Synchronises the `r_lightmap` debug cvar with [`Q3EnhancedMaterial`] assets so toggling
/// lightmap-only mode strips/restores diffuse albedo cleanly in real time.
///
/// While active, only newly created materials (map loads, remap targets, model cache
/// variants) need stripping: they are detected by the asset count changing or an
/// [`AssetEvent::Added`], never by `Assets` change detection, which every animated material
/// write in [`update_q3_materials_system`] trips (#218).
pub fn sync_lightmap_debug_system(
    cvars: Option<Res<crate::ui::CvarStore>>,
    devtools: Option<Res<crate::ui::DevToolsState>>,
    mut state: ResMut<LightmapDebugState>,
    mut materials: ResMut<Assets<Q3EnhancedMaterial>>,
    mut asset_events: MessageReader<AssetEvent<Q3EnhancedMaterial>>,
    mut last_len: Local<usize>,
) {
    let enabled = cvars
        .as_ref()
        .and_then(|c| c.0.get_bool("r_lightmap"))
        .or_else(|| devtools.as_ref().map(|d| d.lightmaps_only))
        .unwrap_or(false);
    let mut added = false;
    for event in asset_events.read() {
        added |= matches!(event, AssetEvent::Added { .. });
    }
    let mat_len = materials.len();
    let need_apply = enabled != state.active || (enabled && (added || mat_len != *last_len));
    *last_len = mat_len;
    if need_apply {
        apply_lightmap_debug_mode(enabled, &mut state, &mut materials);
        *last_len = materials.len();
    }
}

/// GPU form of the map's localized fog volumes (first [`Q3_MAX_FOG_VOLUMES`]).
#[must_use]
pub fn q3_fog_volume_uniforms(volumes: &[super::fog::FogVolume]) -> Vec<Q3FogVolumeUniform> {
    volumes
        .iter()
        .take(Q3_MAX_FOG_VOLUMES)
        .map(Q3FogVolumeUniform::from_volume)
        .collect()
}

/// ET `R_CreateFogImage` texel (`16 x 16`, S = distance, T = depth) as an alpha in `0..=1`
/// (mirror of `q3_fog_texel` in `q3_enhanced.wgsl`).
#[must_use]
pub fn fog_image_texel(x: i32, y: i32) -> f32 {
    if x <= 0 {
        return 0.0;
    }
    if x >= 15 {
        return 1.0;
    }
    let a = (270.0 * (x as f32 / 16.0) * (y as f32 / 16.0)).floor();
    a.min(255.0) / 255.0
}

/// `tr.fogImage` sampled at `(s, t)` with `GL_LINEAR` / `GL_CLAMP_TO_EDGE` (mirror of
/// `q3_fog_image`).
#[must_use]
pub fn fog_image_alpha(s: f32, t: f32) -> f32 {
    let p = Vec2::new(s, t) * 16.0 - Vec2::splat(0.5);
    let i = p.floor();
    let f = p - i;
    let (x0, y0) = (i.x as i32, i.y as i32);
    let c = |v: i32| v.clamp(0, 15);
    let a = fog_image_texel(c(x0), c(y0)).lerp(fog_image_texel(c(x0 + 1), c(y0)), f.x);
    let b = fog_image_texel(c(x0), c(y0 + 1)).lerp(fog_image_texel(c(x0 + 1), c(y0 + 1)), f.x);
    a.lerp(b, f.y)
}

/// ET:Legacy `RB_CalcFogTexCoords` + `RB_FogPass` for the point `pos` (id Tech 3 Z-up) seen
/// from `eye` looking along `forward`: `(fog colour, blend alpha)` of the first volume
/// containing `pos`, or zero alpha outside every volume and while `eye` is inside the volume
/// (the camera-wide fog of [`super::fog::GlobalFogState::effective`] covers that). Mirror of
/// `q3_brush_fog` in `q3_enhanced.wgsl`.
#[must_use]
pub fn brush_fog(volumes: &[Q3FogVolumeUniform], pos: Vec3, eye: Vec3, forward: Vec3) -> Vec4 {
    for v in volumes.iter().take(Q3_MAX_FOG_VOLUMES) {
        let (mins, maxs) = (v.mins.truncate(), v.maxs.truncate());
        if pos.cmplt(mins - Vec3::ONE).any() || pos.cmpgt(maxs + Vec3::ONE).any() {
            continue;
        }
        if eye.cmpge(mins).all() && eye.cmple(maxs).all() {
            return Vec4::ZERO;
        }
        let tc_scale = v.mins.w;
        let s = (pos - eye).dot(forward) * tc_scale;
        let (mut t, mut eye_t) = (0.0, 1.0);
        if v.maxs.w > 0.5 {
            let n = v.surface.truncate();
            t = (v.surface.w - pos.dot(n)) * tc_scale;
            eye_t = (v.surface.w - eye.dot(n)) * tc_scale;
        }
        if eye_t >= 0.0 {
            t += eye_t;
        }
        return v.color.truncate().extend(fog_image_alpha(s, t));
    }
    Vec4::ZERO
}

/// CPU mirror of `q3_hash21` in `q3_enhanced.wgsl` (WGSL `fract(x) = x - floor(x)`).
#[inline]
#[must_use]
fn q3_hash21_cpu(p: Vec2) -> f32 {
    let fract = |v: f32| v - v.floor();
    let p3 = Vec3::new(
        fract(p.x * 0.1031),
        fract(p.y * 0.1031),
        fract(p.x * 0.1031),
    );
    let d = p3.dot(Vec3::new(p3.y, p3.z, p3.x) + Vec3::splat(33.33));
    fract((p3.x + p3.y) * d)
}

/// CPU mirror of `q3_noise2` in `q3_enhanced.wgsl`.
#[inline]
#[must_use]
fn q3_noise2_cpu(p: Vec2) -> f32 {
    let i = p.floor();
    let f = p - i;
    let u = f * f * (Vec2::splat(3.0) - 2.0 * f);
    let a = q3_hash21_cpu(i);
    let b = q3_hash21_cpu(i + Vec2::X);
    let c = q3_hash21_cpu(i + Vec2::Y);
    let d = q3_hash21_cpu(i + Vec2::ONE);
    a.lerp(b, u.x).lerp(c.lerp(d, u.x), u.y)
}

/// CPU mirror of `q3_water_fbm` in `q3_enhanced.wgsl`.
#[must_use]
fn q3_water_fbm_cpu(mut p: Vec2) -> f32 {
    let mut acc = 0.0_f32;
    let mut amp = 0.55_f32;
    for _ in 0..3 {
        acc += q3_noise2_cpu(p) * amp;
        let rx = 0.8 * p.x + 0.6 * p.y;
        let ry = -0.6 * p.x + 0.8 * p.y;
        p = Vec2::new(rx, ry) * 2.07 + Vec2::new(17.3, 9.2);
        amp *= 0.48;
    }
    acc.clamp(0.0, 1.0)
}

/// Smooth Hermite interpolation mirroring WGSL `smoothstep`.
#[inline]
#[must_use]
fn smoothstep_cpu(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0).max(1e-6)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// CPU mirror of `Q3WaterWaveSample` in `q3_enhanced.wgsl` (#5).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WaterWaveSampleCpu {
    /// Analytical horizontal wave slope `(dh/dx, dh/dz)`.
    pub slope: Vec2,
    /// Normalized wave height in `[0, 1]`.
    pub height: f32,
    /// Wave crest factor in `[0, 1]`.
    pub crest: f32,
}

/// CPU mirror of `sample_water_waves` in `q3_enhanced.wgsl` (#5): multi-scale world-space domain
/// warping before octave 0, cross-directional swell breakup, and relaxed mid-range distance AA.
#[must_use]
pub fn sample_water_waves_cpu(
    world_xz: Vec2,
    time_sec: f32,
    quality: f32,
    cam_dist: f32,
    flow: Vec2,
    exp_waves: bool,
) -> WaterWaveSampleCpu {
    let flow_len = flow.length();
    let flow_dir = if flow_len > 0.02 {
        flow / flow_len.max(1e-4)
    } else {
        Vec2::new(0.84, 0.54)
    };
    let advect = flow_dir * (flow_len * 36.0).min(28.0) * time_sec;
    let p_base = world_xz - advect;

    let warp_t = time_sec * 0.14;
    let macro_p = p_base * 0.0042;
    let warp_macro = Vec2::new(
        q3_noise2_cpu(macro_p + Vec2::new(warp_t, -warp_t * 0.7)) - 0.5,
        q3_noise2_cpu(macro_p + Vec2::new(19.7 - warp_t * 0.6, 7.3 + warp_t * 0.9)) - 0.5,
    ) * 68.0;
    let mid_p = p_base * 0.0135;
    let warp_mid = Vec2::new(
        q3_noise2_cpu(mid_p + Vec2::new(-warp_t * 1.3, warp_t * 1.1)) - 0.5,
        q3_noise2_cpu(mid_p + Vec2::new(5.9 + warp_t * 1.2, 23.1 - warp_t * 0.8)) - 0.5,
    ) * 24.0;
    let p = p_base + warp_macro + warp_mid;

    const DIRS: [Vec2; 7] = [
        Vec2::new(0.866, 0.500),
        Vec2::new(-0.574, 0.819),
        Vec2::new(0.259, -0.966),
        Vec2::new(-0.927, -0.375),
        Vec2::new(0.731, -0.682),
        Vec2::new(-0.342, 0.940),
        Vec2::new(0.978, 0.208),
    ];
    const FREQS: [f32; 7] = [0.019, 0.031, 0.050, 0.082, 0.132, 0.215, 0.345];
    const SPEEDS: [f32; 7] = [1.25, 1.68, 2.15, 2.74, 3.42, 4.18, 5.10];
    const AMPS: [f32; 7] = [0.082, 0.080, 0.074, 0.064, 0.050, 0.036, 0.024];

    let octaves = if quality >= 0.75 { 7 } else { 5 };
    let exp_boost = if exp_waves { 1.22 } else { 1.0 };

    let mut slope = Vec2::ZERO;
    let mut height = 0.0_f32;
    let mut weight_sum = 0.0_f32;
    let mut domain_warp = Vec2::ZERO;

    for i in 0..octaves {
        let d = DIRS[i];
        let perp = Vec2::new(-d.y, d.x);
        let f = FREQS[i];
        let dist_aa = 1.0 / (1.0 + cam_dist * f * 0.0038);
        let env_p = p_base * (f * 0.32)
            + Vec2::new(i as f32 * 11.3, i as f32 * 5.7)
            + perp * (time_sec * 0.18);
        let group_env = 0.55 + 0.90 * q3_noise2_cpu(env_p);
        let phase = (p + domain_warp).dot(d) * f + time_sec * SPEEDS[i] + i as f32 * 1.91;
        let (s, c) = phase.sin_cos();

        let u = (0.5 + 0.5 * s).max(1e-4);
        let sharp = u.powf(1.5);
        let dsharp_du = 1.5 * u.sqrt();
        let a = AMPS[i] * dist_aa * exp_boost * group_env;

        let grad = c * dsharp_du * a;
        slope += d * grad;
        height += (sharp * 2.0 - 1.0) * a;
        weight_sum += a;

        domain_warp += (d * (c * 14.0) + perp * (s * 16.0)) * dist_aa;
    }

    let norm_h = ((height / weight_sum.max(1e-4)) * 0.5 + 0.5).clamp(0.0, 1.0);
    let crest = smoothstep_cpu(0.58, 0.96, norm_h);
    WaterWaveSampleCpu {
        slope: slope * 0.78_f32.lerp(1.15, quality),
        height: norm_h,
        crest,
    }
}

/// Inputs to [`evaluate_water_shading_breakdown`]: a deterministic CPU mirror of `water_hq_active`
/// in `q3_enhanced.wgsl` separating body, reflection, depth, and foam contributions (#5).
#[derive(Debug, Clone, Copy)]
pub struct WaterShadingInputs {
    /// World XZ coordinate of the water fragment (Bevy space).
    pub world_xz: Vec2,
    /// Shader clock in seconds.
    pub time_sec: f32,
    /// Active water quality in `0..=1`.
    pub water_quality: f32,
    /// Camera distance to water fragment.
    pub cam_dist: f32,
    /// View direction from fragment toward camera (unit Bevy Y-up vector).
    pub view_dir: Vec3,
    /// Authored composited water RGBA (linear RGB, coverage alpha).
    pub authored_albedo: Vec4,
    /// `Q3EnhancedUniform::water_tint` (`rgb` tint, `w` Fresnel scale).
    pub water_tint: Vec4,
    /// Whether the water shader uses `Q3_FLAG_LAYER_COVERAGE` (e.g. Battery `ocean_*`).
    pub is_layered_ocean: bool,
    /// Refracted underwater background colour (post-exposure linear).
    pub refracted_bg: Vec3,
    /// Optical ray depth along refracted view (Quake units).
    pub optical_depth: f32,
    /// Vertical water depth above seabed (Quake units).
    pub vertical_depth: f32,
    /// Active `waterfogvars` tint (`rgb` linear, `w` > 0.01 when valid).
    pub water_fog: Vec4,
    /// Post-exposure `GlobalAmbientLight` linear RGB.
    pub ambient_lin: Vec3,
    /// Post-exposure primary directional sun linear RGB (before `0.18 * ndl` scale).
    pub sun_color_lin: Vec3,
    /// Normalized direction toward primary sun (Bevy Y-up).
    pub sun_dir: Vec3,
    /// Optional active distance fog colour (linear RGB) and alpha (`0` when fog is off).
    pub map_fog_linear: Option<Vec4>,
    /// Optional Visual Lab sky probe tint (linear RGB).
    pub ibl_sky_tint: Option<Vec3>,
    /// Depth absorption scale (`exp_wind.w`, `0` uses default `0.0135`).
    pub depth_absorption_scale: f32,
}

/// Separated water shading contributions returned by [`evaluate_water_shading_breakdown`] (#5).
#[derive(Debug, Clone, Copy)]
pub struct WaterShadingBreakdown {
    /// Water body contribution (refraction + Beer-Lambert scatter + authored sea layer, linear).
    pub body: Vec3,
    /// Sky/horizon reflection contribution (`refl_color * fresnel`, linear).
    pub reflection: Vec3,
    /// Calibrated dielectric Fresnel weight in `[0.02, 0.62]`.
    pub fresnel: f32,
    /// Beer-Lambert optical transmittance `(r, g, b)` at `optical_depth`.
    pub depth_transmittance: Vec3,
    /// Shoreline contact foam blend factor in `[0, 0.58]`.
    pub foam_amount: f32,
    /// Overcast-calibrated shoreline foam colour (linear).
    pub foam_color: Vec3,
    /// Final composited water colour (linear, before distance fog).
    pub final_linear: Vec3,
    /// Final composited water colour encoded to display sRGB (`0..=1`, before distance fog).
    pub final_srgb: Vec3,
}

/// Evaluates the separated body / reflection / depth / foam breakdown matching `water_hq_active`
/// in `q3_enhanced.wgsl` (#5).
#[must_use]
pub fn evaluate_water_shading_breakdown(inputs: &WaterShadingInputs) -> WaterShadingBreakdown {
    let ws = sample_water_waves_cpu(
        inputs.world_xz,
        inputs.time_sec,
        inputs.water_quality,
        inputs.cam_dist,
        Vec2::ZERO,
        false,
    );
    let n = Vec3::new(ws.slope.x, 1.0, ws.slope.y).normalize_or(Vec3::Y);
    let v = inputs.view_dir.normalize_or(Vec3::Y);

    let amb_lin = inputs
        .ambient_lin
        .clamp(Vec3::splat(0.02), Vec3::splat(1.5));
    let sun_dir = inputs.sun_dir.normalize_or(Vec3::Y);
    let sun_ndl = n.dot(sun_dir).max(0.12);
    let sun_lin = (inputs.sun_color_lin * 0.18 * sun_ndl).clamp(Vec3::ZERO, Vec3::splat(1.1));
    let illum = (amb_lin * 0.30 + sun_lin).clamp(Vec3::splat(0.04), Vec3::splat(0.95));

    let authored_tint =
        inputs.authored_albedo.truncate() * Vec3::ONE.lerp(inputs.water_tint.truncate(), 0.28);
    let default_deep = Vec3::new(0.016, 0.036, 0.048).lerp(authored_tint * 0.72, 0.72);
    let deep_albedo = if inputs.water_fog.w >= 0.01 {
        (inputs.water_fog.truncate() * 0.58).lerp(authored_tint * 0.55, 0.35)
    } else {
        default_deep
    };
    let authored_lum = inputs
        .authored_albedo
        .truncate()
        .dot(Vec3::new(0.2126, 0.7152, 0.0722));
    let wave_shade =
        0.74_f32.lerp(1.24, ws.height) * 0.86_f32.lerp(1.16, (authored_lum * 6.0).clamp(0.0, 1.0));
    let deep_scatter =
        deep_albedo * (illum * 0.90).clamp(Vec3::splat(0.05), Vec3::splat(0.85)) * wave_shade;
    let depth_k = if inputs.depth_absorption_scale > 0.001 {
        inputs.depth_absorption_scale.max(0.005) * 1.15
    } else {
        0.0135
    };
    let sigma = Vec3::new(1.75, 0.96, 0.68) * depth_k;
    let transmittance = Vec3::new(
        (-inputs.optical_depth * sigma.x).exp(),
        (-inputs.optical_depth * sigma.y).exp(),
        (-inputs.optical_depth * sigma.z).exp(),
    );
    let mut body = inputs.refracted_bg * transmittance + deep_scatter * (Vec3::ONE - transmittance);
    let authored_illum = (illum * 1.05).clamp(Vec3::splat(0.18), Vec3::splat(1.05));
    let authored_layer = authored_tint * authored_illum * 0.84_f32.lerp(1.16, ws.height);
    let depth_authored_ramp = smoothstep_cpu(4.0, 40.0, inputs.optical_depth);
    let base_authored_w = if inputs.is_layered_ocean || inputs.authored_albedo.w >= 0.72 {
        0.54
    } else {
        0.28
    };
    let authored_mix =
        (base_authored_w * 0.45_f32.lerp(1.0, depth_authored_ramp)).clamp(0.12, 0.58);
    body = body.lerp(authored_layer, authored_mix);

    let n_dot_v = n.dot(v).clamp(0.0, 1.0);
    let grazing_cap = 0.62_f32.lerp(0.48, (inputs.cam_dist / 2400.0).clamp(0.0, 1.0));
    let fresnel =
        ((0.02 + 0.72 * (1.0 - n_dot_v).powf(4.2)) * inputs.water_tint.w).clamp(0.02, grazing_cap);

    let mut refl_dir = -v - 2.0 * (-v).dot(n) * n;
    refl_dir.y = refl_dir.y.max(0.015);
    refl_dir = refl_dir.normalize_or(Vec3::Y);

    let elev = refl_dir.y.clamp(0.0, 1.0);
    let base_sky =
        (amb_lin * Vec3::new(0.11, 0.14, 0.18)).clamp(Vec3::splat(0.02), Vec3::splat(0.16));
    let mut horizon = base_sky * Vec3::new(1.06, 1.08, 1.10);
    let mut zenith = base_sky * Vec3::new(0.54, 0.64, 0.82);
    if let Some(ibl) = inputs.ibl_sky_tint {
        let ibl_tint = (ibl * 0.90).clamp(Vec3::splat(0.02), Vec3::splat(0.36));
        horizon = horizon.lerp(ibl_tint * Vec3::new(0.88, 0.93, 1.00), 0.65);
        zenith = zenith.lerp(ibl_tint * Vec3::new(0.50, 0.60, 0.78), 0.72);
    }
    if let Some(fog_lin) = inputs.map_fog_linear
        && fog_lin.w > 0.0
    {
        let fog_horizon = (fog_lin.truncate() * 0.65).clamp(Vec3::splat(0.02), Vec3::splat(0.22));
        let fog_mix = 0.42 * fog_lin.w;
        horizon = horizon.lerp(fog_horizon, fog_mix);
        zenith = zenith.lerp(fog_horizon * Vec3::new(0.56, 0.64, 0.78), fog_mix * 0.40);
    }
    let cloud_uv = Vec2::new(refl_dir.x, refl_dir.z) / (elev + 0.28).max(0.28) * 0.85;
    let cloud_var =
        q3_noise2_cpu(cloud_uv) * 0.65 + q3_noise2_cpu(cloud_uv * 2.3 + Vec2::new(4.7, 9.1)) * 0.35;
    let cloud_shade = 0.78_f32.lerp(1.16, cloud_var);
    let mut sky_fb = horizon.lerp(zenith, elev.powf(0.52)) * cloud_shade;
    let sun_align = refl_dir.dot(sun_dir).max(0.0);
    let sun_glow_col = (inputs.sun_color_lin * 0.22).clamp(Vec3::ZERO, Vec3::splat(1.4));
    sky_fb += sun_glow_col * sun_align.powf(14.0) * 0.38;
    sky_fb *= 0.82_f32.lerp(
        1.18,
        (0.5 + ws.slope.dot(Vec2::splat(0.7)) * 1.4).clamp(0.0, 1.0),
    );

    let reflection = sky_fb * fresnel;
    let mut col = body.lerp(sky_fb, fresnel);

    let shore_depth = inputs.optical_depth.min(inputs.vertical_depth * 1.25);
    let f_warp = Vec2::new(
        q3_water_fbm_cpu(
            inputs.world_xz * 0.028 + Vec2::new(inputs.time_sec * 0.07, -inputs.time_sec * 0.05),
        ) - 0.5,
        q3_water_fbm_cpu(
            inputs.world_xz * 0.028
                + Vec2::new(11.4 - inputs.time_sec * 0.06, 6.2 + inputs.time_sec * 0.08),
        ) - 0.5,
    ) * 10.0;
    let fp = inputs.world_xz + f_warp;
    let foam_macro =
        q3_water_fbm_cpu(fp * 0.045 + Vec2::new(inputs.time_sec * 0.11, -inputs.time_sec * 0.09));
    let foam_detail =
        q3_water_fbm_cpu(fp * 0.17 - Vec2::new(inputs.time_sec * 0.16, inputs.time_sec * 0.13));
    let lacy = foam_macro * 0.52 + foam_detail * 0.48;
    let contact_width = 2.5_f32.lerp(8.0, foam_macro);
    let contact_mask =
        (1.0 - smoothstep_cpu(0.4, contact_width, shore_depth)) * smoothstep_cpu(0.36, 0.72, lacy);
    let meniscus =
        (1.0 - smoothstep_cpu(0.2, 3.5, shore_depth)) * smoothstep_cpu(0.28, 0.62, foam_detail);
    let foam_amount = (contact_mask * 0.62 + meniscus * 0.32).clamp(0.0, 0.58);
    let foam_color =
        Vec3::new(0.76, 0.81, 0.86) * (illum * 0.72).clamp(Vec3::splat(0.08), Vec3::splat(0.45));
    col = col.lerp(foam_color, foam_amount);

    WaterShadingBreakdown {
        body,
        reflection,
        fresnel,
        depth_transmittance: transmittance,
        foam_amount,
        foam_color,
        final_linear: col,
        final_srgb: super::fog::srgb_encode_vec3(col),
    }
}

/// Map- / cvar-wide uniforms every [`Q3EnhancedMaterial`] carries: the localized fog volumes
/// (#279), the `r_overBrightBits` display gain (#285), and the camera's active liquid medium.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Q3SharedUniforms {
    /// Packed fog volumes.
    pub fog_volumes: Vec<Q3FogVolumeUniform>,
    /// Generation of [`Self::fog_volumes`] (bumped on every change).
    pub fog_generation: u32,
    /// `tr.overbrightBits` (`r_overBrightBits`, `0..=2`).
    pub overbright_bits: f32,
    /// Camera submersion medium shader code (`0` = air, `1` = water, `2` = slime, `3` = lava).
    pub underwater_medium: u32,
    /// Bevy-space Y elevation of the liquid surface above a submerged camera.
    pub water_surface_y: f32,
    /// Non-zero when [`Self::water_surface_y`] is valid.
    pub water_surface_valid: u32,
    /// Night lighting amount ([`Q3EnhancedUniform::night_q`] fixed point).
    pub night_q: u32,
}

impl Q3SharedUniforms {
    /// Whether any value differs from the stock defaults (no fog volumes, no overbright, air).
    #[must_use]
    pub fn is_default(&self) -> bool {
        self.fog_volumes.is_empty()
            && self.overbright_bits == 0.0
            && self.underwater_medium == 0
            && self.water_surface_valid == 0
            && self.night_q == 0
    }

    /// `fog_info` a material with `flags` should carry.
    #[must_use]
    pub fn fog_info_for(&self, flags: u32) -> UVec4 {
        if (flags & Q3_FLAG_FOG_PASS) != 0 && !self.fog_volumes.is_empty() {
            UVec4::new(
                self.fog_volumes.len() as u32,
                self.fog_generation,
                self.underwater_medium,
                0,
            )
        } else {
            UVec4::new(0, 0, self.underwater_medium, 0)
        }
    }

    /// Whether `params` is out of date.
    #[must_use]
    pub fn needs_update(&self, params: &Q3EnhancedUniform) -> bool {
        params.fog_info.truncate() != self.fog_info_for(params.flags).truncate()
            || params.light_params.z != self.overbright_bits
            || params.water_surface_valid != self.water_surface_valid
            || (self.water_surface_valid != 0
                && params.water_surface_y.to_bits() != self.water_surface_y.to_bits())
            || params.night_q != self.night_q
    }

    /// Writes the shared values into `params`, preserving any per-material water diagnostic mode
    /// in `fog_info.w`.
    pub fn apply(&self, params: &mut Q3EnhancedUniform) {
        let target_fog_info = self
            .fog_info_for(params.flags)
            .truncate()
            .extend(params.fog_info.w);
        if params.fog_info != target_fog_info {
            let volumes_changed =
                params.fog_info.x != target_fog_info.x || params.fog_info.y != target_fog_info.y;
            params.fog_info = target_fog_info;
            if volumes_changed {
                params.fog_volumes = [Q3FogVolumeUniform::default(); Q3_MAX_FOG_VOLUMES];
                if params.fog_info.x > 0 {
                    for (slot, volume) in params.fog_volumes.iter_mut().zip(&self.fog_volumes) {
                        *slot = *volume;
                    }
                }
            }
        }
        params.light_params.z = self.overbright_bits;
        params.water_surface_y = self.water_surface_y;
        params.water_surface_valid = self.water_surface_valid;
        params.night_q = self.night_q;
    }
}

/// [`update_q3_materials_system`] bookkeeping of [`Q3SharedUniforms`].
#[derive(Debug, Default)]
pub struct Q3SharedUniformSync {
    shared: Q3SharedUniforms,
    /// Set when [`Q3SharedUniforms::night_q`] changed outside `sync_shared_uniforms_inner`.
    night_dirty: bool,
    initialized: bool,
    last_len: usize,
    last_materials_tick: Option<bevy::ecs::change_detection::Tick>,
    scratch: Vec<AssetId<Q3EnhancedMaterial>>,
}

/// Brings every material up to date with the shared uniforms. Runs when fog/render cvars change
/// or when `Assets<Q3EnhancedMaterial>` was mutated (e.g. newly added map / model / remap
/// materials), and exits in O(1) with zero allocations on steady-state frames.
///
/// Returns `true` when the material table was scanned, `false` on the O(1) fast path.
fn sync_shared_uniforms_inner(
    sync: &mut Q3SharedUniformSync,
    fog: Option<&super::fog::GlobalFogState>,
    render_cvars: Option<&super::image_quality::RenderCvarState>,
    inputs_changed: bool,
    materials_mutated: bool,
    materials: &mut Assets<Q3EnhancedMaterial>,
) -> bool {
    let mut changed = std::mem::take(&mut sync.night_dirty);
    if !sync.initialized || inputs_changed {
        // `r_wolffog 0` skips `RB_FogPass`.
        let wolf_fog = render_cvars.is_none_or(|c| c.wolf_fog);
        let volumes = fog
            .filter(|_| wolf_fog)
            .map_or_else(Vec::new, |f| q3_fog_volume_uniforms(&f.volumes));
        if volumes != sync.shared.fog_volumes {
            if let Some(f) = fog
                && f.volumes.len() > Q3_MAX_FOG_VOLUMES
            {
                tracing::warn!(
                    volumes = f.volumes.len(),
                    max = Q3_MAX_FOG_VOLUMES,
                    "map has more localized fog volumes than materials project"
                );
            }
            sync.shared.fog_volumes = volumes;
            sync.shared.fog_generation = sync.shared.fog_generation.wrapping_add(1);
            changed = true;
        }
        let bits = render_cvars.map_or(0.0, |c| c.brightness.clamped().overbright_bits as f32);
        if bits != sync.shared.overbright_bits {
            sync.shared.overbright_bits = bits;
            changed = true;
        }
        let underwater_medium = fog.map_or(0, |f| f.active_medium().shader_code());
        if underwater_medium != sync.shared.underwater_medium {
            sync.shared.underwater_medium = underwater_medium;
            changed = true;
        }
        let (water_surface_y, water_surface_valid) = match fog
            .filter(|f| f.underwater)
            .and_then(|f| f.water_surface_y)
            .filter(|y| y.is_finite())
        {
            Some(y) => (y, 1u32),
            None => (0.0, 0u32),
        };
        if water_surface_valid != sync.shared.water_surface_valid
            || (water_surface_valid != 0
                && water_surface_y.to_bits() != sync.shared.water_surface_y.to_bits())
        {
            sync.shared.water_surface_y = water_surface_y;
            sync.shared.water_surface_valid = water_surface_valid;
            changed = true;
        }
    }
    let len = materials.len();
    let len_changed = len != sync.last_len;
    if sync.initialized
        && !changed
        && (sync.shared.is_default() || (!materials_mutated && !len_changed))
    {
        sync.last_len = len;
        return false;
    }
    sync.initialized = true;
    sync.last_len = len;
    sync.scratch.clear();
    sync.scratch.extend(
        materials
            .iter()
            .filter(|(_, m)| sync.shared.needs_update(&m.extension.params))
            .map(|(id, _)| id),
    );
    if !sync.scratch.is_empty() {
        tracing::debug!(
            materials = sync.scratch.len(),
            fog_volumes = sync.shared.fog_volumes.len(),
            overbright_bits = sync.shared.overbright_bits,
            "synced shared material uniforms"
        );
    }
    for id in sync.scratch.drain(..) {
        if let Some(m) = materials.get(id)
            && sync.shared.needs_update(&m.extension.params)
            && let Some(mut material) = materials.get_mut(id)
        {
            sync.shared.apply(&mut material.extension.params);
        }
    }
    true
}

#[cfg(test)]
fn sync_shared_uniforms(
    sync: &mut Q3SharedUniformSync,
    fog: Option<&super::fog::GlobalFogState>,
    render_cvars: Option<&super::image_quality::RenderCvarState>,
    materials: &mut Assets<Q3EnhancedMaterial>,
) {
    sync_shared_uniforms_inner(sync, fog, render_cvars, true, true, materials);
}

/// Per-frame system updating CPU-evaluated `Q3EnhancedMaterial` animations (`animMap` frame
/// switches and `noise` waves) and synchronizing preset exposure/water-quality/grading changes
/// live. GPU-animated materials (`tcMod`, water, `sin`/`triangle`/`square`/`sawtooth` waves)
/// read `globals.time` directly in `q3_enhanced.wgsl` and require zero CPU mutations per frame.
/// Also keeps the shared fog-volume / overbright uniforms ([`Q3SharedUniforms`]) in sync.
#[allow(clippy::too_many_arguments)]
pub fn update_q3_materials_system(
    time: Res<Time>,
    settings: Res<RenderSettings>,
    fog: Option<Res<super::fog::GlobalFogState>>,
    render_cvars: Option<Res<super::image_quality::RenderCvarState>>,
    mut materials: ResMut<Assets<Q3EnhancedMaterial>>,
    mut material_events: MessageReader<AssetEvent<Q3EnhancedMaterial>>,
    mut animations: ResMut<Q3MaterialAnimations>,
    mut scratch_ids: Local<Vec<AssetId<Q3EnhancedMaterial>>>,
    mut shared: Local<Q3SharedUniformSync>,
    night: Option<Res<super::night::NightLighting>>,
) {
    let night_q = night.as_deref().map_or(0, |n| {
        (n.effective_amount().clamp(0.0, 1.0) * 65535.0).round() as u32
    });
    if night_q != shared.shared.night_q {
        shared.shared.night_q = night_q;
        shared.night_dirty = true;
    }
    let inputs_changed = !shared.initialized
        || shared.night_dirty
        || fog.as_ref().is_some_and(|f| f.is_changed())
        || render_cvars.as_ref().is_some_and(|c| c.is_changed());
    scratch_ids.clear();
    for ev in material_events.read() {
        if let AssetEvent::Added { id } = ev {
            scratch_ids.push(*id);
        }
    }
    if inputs_changed {
        sync_shared_uniforms_inner(
            &mut shared,
            fog.as_deref(),
            render_cvars.as_deref(),
            true,
            true,
            &mut materials,
        );
    } else if !shared.shared.is_default() && !scratch_ids.is_empty() {
        // O(delta): only newly added materials need the current shared fog / overbright uniforms.
        for id in scratch_ids.drain(..) {
            if let Some(m) = materials.get(id)
                && shared.shared.needs_update(&m.extension.params)
                && let Some(mut mat) = materials.get_mut(id)
            {
                shared.shared.apply(&mut mat.extension.params);
            }
        }
        shared.last_len = materials.len();
    } else {
        shared.last_len = materials.len();
    }
    let elapsed_f64 = time.elapsed_secs_f64();
    let elapsed_wave = wrap_shader_clock_f32(elapsed_f64);
    // `remapShader` targets run their stage clock from `globals.time - timeOffset` (#286).
    let elapsed_wrapped = time.elapsed_secs_wrapped();
    if settings.is_changed() {
        let lightmap_exposure = settings.lightmap_exposure();
        let water_quality = settings.water_quality();

        scratch_ids.clear();
        for (id, material) in materials.iter() {
            let p = &material.extension.params;
            let want_flags = preset_shader_flags(p.flags, &settings);
            let want_transmission = if (p.flags & Q3_FLAG_IS_WATER) != 0
                && material.base.alpha_mode == AlphaMode::Blend
                && water_quality > 0.05
            {
                1.0
            } else {
                0.0
            };
            if p.runtime.y != 1.0
                || p.runtime.z != water_quality
                || p.light_params.x != lightmap_exposure
                || p.flags != want_flags
                || material.base.lightmap_exposure != lightmap_exposure
                || (material.base.specular_transmission - want_transmission).abs() > 1e-4
            {
                scratch_ids.push(id);
            }
        }
        for id in scratch_ids.drain(..) {
            if let Some(mut material) = materials.get_mut(id) {
                let want_transmission = if (material.extension.params.flags & Q3_FLAG_IS_WATER) != 0
                    && material.base.alpha_mode == AlphaMode::Blend
                    && water_quality > 0.05
                {
                    1.0
                } else {
                    0.0
                };
                material.extension.params.runtime.y = 1.0;
                material.extension.params.runtime.z = water_quality;
                material.extension.params.light_params.x = lightmap_exposure;
                material.extension.params.flags =
                    preset_shader_flags(material.extension.params.flags, &settings);
                material.base.lightmap_exposure = lightmap_exposure;
                material.base.specular_transmission = want_transmission;
            }
        }
    }

    if animations.entries.is_empty() {
        return;
    }

    scratch_ids.clear();
    for (&id, anim) in &mut animations.entries {
        let Some(mat_ref) = materials.get(id) else {
            scratch_ids.push(id);
            continue;
        };
        let time_offset = mat_ref.extension.params.light_params.w;
        let (stage_time_f64, stage_wave_f32) = if time_offset == 0.0 || !time_offset.is_finite() {
            (elapsed_f64, elapsed_wave)
        } else {
            let shifted = elapsed_wrapped - time_offset;
            (f64::from(shifted), shifted)
        };

        let base_color = anim
            .base
            .has_cpu_wave()
            .then(|| anim.base.color_mod(stage_wave_f32));
        let base_color_changed =
            base_color.is_some_and(|c| c != mat_ref.extension.params.base_color_mod);
        let base_next_frame = anim
            .base
            .has_anim_map()
            .then(|| anim.base.frame_at_f64(stage_time_f64))
            .filter(|&f| f != anim.base.current_frame && f < anim.base.anim_frames.len());

        let mut layer_colors: [Option<Vec4>; Q3_MAX_STAGE_LAYERS] = [None; Q3_MAX_STAGE_LAYERS];
        let mut layer_frames: [Option<usize>; Q3_MAX_STAGE_LAYERS] = [None; Q3_MAX_STAGE_LAYERS];
        let mut any_layer_changed = false;

        for (index, layer) in anim.layers.iter().enumerate().take(Q3_MAX_STAGE_LAYERS) {
            if layer.has_cpu_wave() {
                let c = layer.color_mod(stage_wave_f32);
                if c != mat_ref.extension.params.layers[index].color {
                    layer_colors[index] = Some(c);
                    any_layer_changed = true;
                }
            }
            if layer.has_anim_map() {
                let f = layer.frame_at_f64(stage_time_f64);
                if f != layer.current_frame && f < layer.anim_frames.len() {
                    layer_frames[index] = Some(f);
                    any_layer_changed = true;
                }
            }
        }

        if !base_color_changed && base_next_frame.is_none() && !any_layer_changed {
            continue;
        }

        let Some(mut material) = materials.get_mut(id) else {
            continue;
        };
        if let Some(c) = base_color
            && base_color_changed
        {
            material.extension.params.base_color_mod = c;
        }
        if let Some(frame) = base_next_frame
            && let Some(handle) = anim.base.anim_frames.get(frame)
        {
            anim.base.current_frame = frame;
            material.base.base_color_texture = Some(handle.clone());
            if material.base.emissive_texture.is_some() {
                material.base.emissive_texture = Some(handle.clone());
            }
        }
        for (index, layer) in anim.layers.iter_mut().enumerate().take(Q3_MAX_STAGE_LAYERS) {
            if let Some(c) = layer_colors[index] {
                material.extension.params.layers[index].color = c;
            }
            if let Some(frame) = layer_frames[index]
                && let Some(handle) = layer.anim_frames.get(frame)
                && let Some(texture) = material.extension.layer_texture_mut(index)
            {
                layer.current_frame = frame;
                *texture = Some(handle.clone());
            }
        }
    }

    for dead_id in scratch_ids.drain(..) {
        animations.entries.remove(&dead_id);
    }
    // Capture `last_changed()` after all our own mutations (`settings` / `animations`).
    shared.last_materials_tick = Some(materials.last_changed());
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::render::render_resource::TextureFormat;
    use etgold_shader::{DeformVertexes, ShaderLibrary, WaveForm, WaveFunc};

    fn library(script: &str) -> ShaderLibrary {
        let mut lib = ShaderLibrary::new();
        lib.add_script(script);
        lib
    }

    const TERRAIN_SCRIPT: &str = r"
        textures/mp_siwa/lmterrain_0to1
        {
            q3map_baseshader textures/mp_siwa/lmterrain_base
            surfaceparm gravelsteps
            {
                map textures/desert_sd/sand_wave_desert.tga
                rgbgen identity
            }
            {
                map textures/desert_sd/grass_sand_flat.tga
                rgbgen identity
                alphaGen vertex
                blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
            }
            {
                map $lightmap
                blendFunc GL_DST_COLOR GL_ZERO
            }
            {
                map textures/detail_sd/sanddetail.tga
                blendFunc GL_DST_COLOR GL_SRC_COLOR
                detail
                tcMod scale 6 6
            }
        }
        textures/sfx/wilsflame1
        {
            cull none
            {
                animMap 10 textures/sfx/flame1.tga textures/sfx/flame2.tga textures/sfx/flame3.tga
                blendFunc GL_ONE GL_ONE
                rgbGen wave inverseSawtooth 0 1 0 10
            }
            {
                map textures/sfx/flameball.tga
                blendFunc GL_ONE GL_ONE
                rgbGen wave sin .6 .2 0 .6
            }
        }
        textures/props_sd/wires
        {
            cull disable
            {
                map textures/props_sd/wires.tga
                alphaFunc GE128
                depthWrite
                rgbGen vertex
            }
        }
        models/mapobjects/plants_sd/bush_desert1
        {
            cull disable
            implicitMask -
        }
        textures/test/fullbright_sign
        {
            {
                map textures/test/sign.tga
            }
        }
        textures/test/filter_decal
        {
            polygonOffset
            {
                map textures/test/shadow.tga
                blendFunc filter
            }
        }
        textures/test/flag
        {
            deformVertexes autosprite
            {
                map textures/test/flag.tga
                tcGen environment
                blendFunc add
            }
        }
    ";

    #[test]
    fn terrain_stage_plan_composites_vertex_alpha_layer_and_detail() {
        let lib = library(TERRAIN_SCRIPT);
        let terrain = lib.get("textures/mp_siwa/lmterrain_0to1").expect("terrain");
        let plan = plan_stage_layers(terrain);
        assert_eq!(
            plan.base.and_then(|s| s.map.clone()),
            Some(MapSource::Map(
                "textures/desert_sd/sand_wave_desert.tga".to_owned()
            ))
        );
        // Lightmap stage is realised by the Bevy lightmap, not a layer.
        assert_eq!(plan.layers.len(), 2);
        assert_eq!(plan.dropped, 0);

        let blend_layer = build_stage_layer(plan.layers[0], 0.0);
        assert_eq!(
            blend_layer.modes.x,
            blend_factor_code(BlendFactor::SrcAlpha)
        );
        assert_eq!(
            blend_layer.modes.y,
            blend_factor_code(BlendFactor::OneMinusSrcAlpha)
        );
        assert_ne!(blend_layer.modes.z & Q3_LAYER_ACTIVE, 0);
        assert_ne!(blend_layer.modes.z & Q3_LAYER_ALPHA_VERTEX, 0);
        assert_eq!(blend_layer.modes.z & Q3_LAYER_POST_LIGHT, 0);
        assert_eq!(blend_layer.color, Vec4::ONE);

        let detail = build_stage_layer(plan.layers[1], 0.0);
        assert_eq!(detail.modes.x, blend_factor_code(BlendFactor::DstColor));
        assert_eq!(detail.modes.y, blend_factor_code(BlendFactor::SrcColor));
        assert_eq!(detail.tc_matrix, Vec4::new(6.0, 0.0, 0.0, 6.0));

        let settings = RenderSettings::default();
        let u = extract_q3_uniform(terrain, true, &settings);
        assert_eq!(u.light_params.y, 2.0);
        assert_ne!(u.layers[0].modes.z & Q3_LAYER_ACTIVE, 0);
        assert_ne!(u.layers[1].modes.z & Q3_LAYER_ACTIVE, 0);
        assert_eq!(u.layers[2].modes.z & Q3_LAYER_ACTIVE, 0);
        assert_eq!(lighting_model(terrain, true), Q3LightingModel::Lightmap);

        // Terrain batches keep raw vertex alpha but neutral RGB.
        let enc = VertexColorEncoding::for_shader(terrain, true, 1.8);
        assert_eq!(enc.rgb, VertexRgbUse::Neutral);
        assert!(enc.alpha);
        assert_eq!(
            enc.encode([16, 16, 18, 128]),
            [1.0, 1.0, 1.0, 128.0 / 255.0]
        );
    }

    #[test]
    fn additive_layers_go_post_light_and_waves_animate() {
        let lib = library(TERRAIN_SCRIPT);
        let flame = lib.get("textures/sfx/wilsflame1").expect("flame");
        assert_eq!(map_alpha_mode(flame), AlphaMode::Add);
        assert_eq!(lighting_model(flame, false), Q3LightingModel::Fullbright);

        let plan = plan_stage_layers(flame);
        assert_eq!(plan.layers.len(), 1);
        let glow = build_stage_layer(plan.layers[0], 0.0);
        assert_ne!(glow.modes.z & Q3_LAYER_POST_LIGHT, 0);
        // rgbGen wave sin .6 .2 0 .6 at t=0 -> 0.6.
        assert!((glow.color.x - 0.6).abs() < 1e-5);

        let base = plan.base.expect("base stage");
        assert_eq!(stage_texture_frames(base).len(), 3);
        let anim = Q3StageAnimation::new(base, vec![Handle::default(); 3]);
        assert!(anim.is_animated());
        // animMap 10: frame advances every 0.1 s and wraps after 3 frames.
        assert_eq!(anim.frame_at(0.05), 0);
        assert_eq!(anim.frame_at(0.15), 1);
        assert_eq!(anim.frame_at(0.25), 2);
        assert_eq!(anim.frame_at(0.35), 0);
        // inverseSawtooth 0 1 0 10 evaluated on the CPU, clamped to [0, 1].
        let at_quarter = anim.color_mod(0.025);
        assert!((at_quarter.x - 0.75).abs() < 1e-4, "{at_quarter:?}");
    }

    #[test]
    fn vertex_lit_props_and_foliage_use_calibrated_vertex_light() {
        let lib = library(TERRAIN_SCRIPT);
        let wires = lib.get("textures/props_sd/wires").expect("wires");
        assert_eq!(lighting_model(wires, false), Q3LightingModel::VertexLight);
        let u = extract_q3_uniform(wires, false, &RenderSettings::default());
        assert_ne!(u.flags & Q3_FLAG_VERTEX_LIGHT, 0);
        assert_ne!(u.flags & Q3_FLAG_BAKED_LIGHT, 0);
        // ET gamma-space light only in Classic, toggled live by preset changes.
        assert_eq!(u.flags & Q3_FLAG_ET_GAMMA_LIGHT, 0);
        let classic = RenderSettings::with_preset(VisualPreset::Classic);
        let uc = extract_q3_uniform(wires, false, &classic);
        assert_ne!(uc.flags & Q3_FLAG_ET_GAMMA_LIGHT, 0);
        assert_eq!(
            with_et_gamma_light(uc.flags, VisualPreset::EtGold) & Q3_FLAG_ET_GAMMA_LIGHT,
            0
        );
        assert_eq!(u.flags & Q3_FLAG_VERTEX_TINT, 0);
        // ET: rgbGen vertex implies alphaGen vertex.
        assert_ne!(u.flags & Q3_FLAG_BASE_ALPHA_VERTEX, 0);

        let enc = VertexColorEncoding::for_shader(wires, false, 1.8);
        assert_eq!(enc.rgb, VertexRgbUse::Light);
        let warm = enc.encode([200, 160, 110, 255]);
        let expected = super::super::lighting::lightmap_texel_to_linear_hdr([200, 160, 110], 1.8);
        assert_eq!([warm[0], warm[1], warm[2]], expected);
        assert!(warm[0] > warm[1] && warm[1] > warm[2], "warm hue preserved");

        // implicitMask foliage on a LIGHTMAP_BY_VERTEX face (ET exactVertex substitution).
        let bush = lib
            .get("models/mapobjects/plants_sd/bush_desert1")
            .expect("bush");
        assert!(shader_uses_lightmap(bush));
        assert_eq!(lighting_model(bush, false), Q3LightingModel::VertexLight);
        // Vertex light follows ET's gamma-space x4 shift: 16 -> 64/255, never above 1.
        let enc = VertexColorEncoding::for_shader(bush, false, 4.0);
        let dark = enc.encode([16, 16, 16, 255]);
        assert!((dark[0] - (64.0_f32 / 255.0).powf(2.2)).abs() < 1e-5);
        assert!(enc.encode([255, 200, 100, 255])[0] <= 1.0);
        assert_eq!(lighting_model(bush, true), Q3LightingModel::Lightmap);
        assert_eq!(
            VertexColorEncoding::for_shader(bush, true, 1.8).encode([16, 16, 18, 255]),
            [1.0, 1.0, 1.0, 1.0]
        );
    }

    #[test]
    fn lightmap_attachment_and_fullbright_follow_et_stage_semantics() {
        let lib = library(TERRAIN_SCRIPT);
        let sign = lib.get("textures/test/fullbright_sign").expect("sign");
        assert!(!shader_uses_lightmap(sign));
        assert_eq!(lighting_model(sign, false), Q3LightingModel::Fullbright);

        let decal = lib.get("textures/test/filter_decal").expect("decal");
        assert_eq!(map_alpha_mode(decal), AlphaMode::Multiply);
        let u = extract_q3_uniform(decal, false, &RenderSettings::default());
        assert_ne!(u.flags & Q3_FLAG_BASE_OPAQUE_ALPHA, 0);
        assert_eq!(u.flags & Q3_FLAG_BASE_INVERT_FILTER, 0);

        // fueldump `snow_track03`: inverse filter tyre tracks multiply by `1 - src` instead of
        // being drawn as (black) alpha-blended texture.
        let tracks = library(
            r"
            textures/snow_sd/snow_track03
            {
                surfaceparm trans
                polygonOffset
                sort decal
                {
                    map textures/snow_sd/snow_track03.tga
                    blendFunc GL_ZERO GL_ONE_MINUS_SRC_COLOR
                    rgbGen identity
                }
            }
            ",
        );
        let track = tracks.get("textures/snow_sd/snow_track03").expect("track");
        assert_eq!(map_alpha_mode(track), AlphaMode::Multiply);
        assert!(is_multiplicative_surface(track));
        assert_eq!(lighting_model(track, false), Q3LightingModel::Fullbright);
        let u = extract_q3_uniform(track, false, &RenderSettings::default());
        assert_ne!(u.flags & Q3_FLAG_BASE_INVERT_FILTER, 0);
        assert_ne!(u.flags & Q3_FLAG_BASE_OPAQUE_ALPHA, 0);

        // Lightmap-first shaders stay opaque even though the texture stage uses a filter blend.
        let lm_first = library(
            r"
            textures/mp_siwa/sand_dirt
            {
                { map $lightmap
                  rgbGen identity }
                { map textures/desert_sd/sand_dirt_medium.tga
                  blendFunc filter }
            }
            ",
        );
        let sand = lm_first.get("textures/mp_siwa/sand_dirt").expect("sand");
        assert_eq!(map_alpha_mode(sand), AlphaMode::Opaque);
        assert!(shader_uses_lightmap(sand));

        // Script-less textures use the default diffuse + lightmap shader.
        let fallback = ShaderLibrary::default_for_texture("textures/test/plain");
        assert!(shader_uses_lightmap(&fallback));
        assert_eq!(
            lighting_model(&fallback, false),
            Q3LightingModel::VertexLight
        );
    }

    #[test]
    fn autosprite_environment_stage_flags() {
        let lib = library(TERRAIN_SCRIPT);
        let flag = lib.get("textures/test/flag").expect("flag");
        assert_eq!(flag.deform_vertexes, vec![DeformVertexes::AutoSprite]);
        let u = extract_q3_uniform(flag, false, &RenderSettings::default());
        assert_ne!(u.flags & Q3_FLAG_BASE_TCGEN_ENV, 0);
    }

    #[test]
    fn static_tcmods_fold_into_affine() {
        let lib = library(
            r"
            textures/test/tc
            {
                {
                    map textures/test/a.tga
                    tcMod scale 0.5 2
                    tcMod transform 0 1.5 1 1.5 2 1
                    tcMod scroll .005 -.001
                    tcMod rotate 90
                }
            }
            ",
        );
        let stage = &lib.get("textures/test/tc").expect("tc").stages[0];
        let (m, o, anim) = stage_tc_params(stage);
        // scale: u'=0.5u, v'=2v; transform: u''=u'*0+v'*1+2, v''=u'*1.5+v'*1.5+1
        assert_eq!(m, Vec4::new(0.0, 2.0, 0.75, 3.0));
        assert_eq!(o, Vec4::new(2.0, 1.0, 0.005, -0.001));
        assert!((anim.x - 90f32.to_radians()).abs() < 1e-6);
    }

    #[test]
    fn base_stage_applies_full_affine_stretch_and_tcgen_vector() {
        let lib = library(
            r"
            textures/test/base_tc
            {
                {
                    map textures/test/a.tga
                    tcGen vector ( 0.01 0 0 ) ( 0 0.02 0 )
                    tcMod scroll 0.1 0
                    tcMod scale 2 4
                    tcMod transform 0 1.5 1 1.5 2 1
                    tcMod swap
                    tcMod stretch sin 1 0.2 0 0.5
                }
            }
            ",
        );
        let shader = lib.get("textures/test/base_tc").expect("base_tc");
        let u = extract_q3_uniform(shader, false, &RenderSettings::default());
        let (m, o, _) = stage_tc_params(&shader.stages[0]);
        // Base and layers share the full static affine (was: `scale` only on the base).
        assert_eq!(u.base_tc_matrix, m);
        assert_eq!(
            u.base_tc_offset.truncate().truncate(),
            o.truncate().truncate()
        );
        // scale 2 4 -> transform -> swap: u'' = 1.5*(2u) + 1.5*(4v) + 1, v'' = 4v + 2.
        assert_eq!(m, Vec4::new(3.0, 6.0, 0.0, 4.0));
        assert_eq!(o.truncate().truncate(), Vec2::new(1.0, 2.0));
        // `scroll` before `scale`/`transform`/`swap` is carried through them like ET:
        // (0.1, 0) -> (0.2, 0) -> transform (0, 0.3) -> swap (0.3, 0).
        assert!((u.tc_mod_a.truncate().truncate() - Vec2::new(0.3, 0.0)).length() < 1e-6);
        let ext = u.stage_ext[0];
        assert_ne!(ext.modes.x & Q3_EXT_TCGEN_VECTOR, 0);
        assert_eq!(ext.tc_vec_s, Vec4::new(0.01, 0.0, 0.0, 0.0));
        assert_eq!(ext.tc_vec_t, Vec4::new(0.0, 0.02, 0.0, 0.0));
        assert_ne!(ext.modes.x & Q3_EXT_STRETCH, 0);
        assert_eq!(ext.modes.y, Q3_WAVE_SIN);
        assert_eq!(ext.tc_stretch, Vec4::new(1.0, 0.2, 0.0, 0.5));
        assert!(u.is_animated());
        assert_ne!(u.flags & Q3_FLAG_HAS_TC_MOD, 0);
        assert_eq!(Q3EnhancedKey::from_params(&u), Q3EnhancedKey::default());
        // Layers carry the same extension.
        let layered = library(
            r"
            textures/test/layer_tc
            {
                { map textures/test/a.tga }
                {
                    map textures/test/b.tga
                    blendFunc filter
                    tcGen vector ( 0 0 0.5 ) ( 0.5 0 0 )
                    tcMod stretch noise 0.9 0.3 0 1
                }
            }
            ",
        );
        let u = extract_q3_uniform(
            layered.get("textures/test/layer_tc").expect("layer"),
            false,
            &RenderSettings::default(),
        );
        let ext = u.stage_ext[1];
        assert_ne!(ext.modes.x & Q3_EXT_TCGEN_VECTOR, 0);
        // `noise` stretch has no GPU form: frozen at its base.
        assert_eq!(ext.modes.y, Q3_WAVE_NONE);
        assert_eq!(ext.tc_stretch.y, 0.0);
    }

    #[test]
    fn alpha_funcs_use_et_cutoffs_and_lt128_inverts_the_test() {
        let lib = library(
            r"
            textures/test/gt0
            {
                {
                    map textures/test/a.tga
                    alphaFunc GT0
                }
            }
            textures/test/lt128
            {
                {
                    map textures/test/a.tga
                    alphaFunc LT128
                }
            }
            textures/test/ge128
            {
                {
                    map textures/test/a.tga
                    alphaFunc GE128
                }
            }
            ",
        );
        let settings = RenderSettings::default();
        let gt0 = lib.get("textures/test/gt0").expect("gt0");
        assert_eq!(map_alpha_mode(gt0), AlphaMode::Mask(1.0 / 255.0));
        let lt = lib.get("textures/test/lt128").expect("lt128");
        let ge = lib.get("textures/test/ge128").expect("ge128");
        assert_eq!(map_alpha_mode(lt), AlphaMode::Mask(0.5));
        assert_ne!(
            extract_q3_uniform(lt, false, &settings).flags & Q3_FLAG_ALPHA_LT128,
            0
        );
        assert_eq!(
            extract_q3_uniform(ge, false, &settings).flags & Q3_FLAG_ALPHA_LT128,
            0
        );
        // CPU mirror of the shader test: LT128 keeps alpha < 0.5 and rejects alpha >= 0.5.
        let lt128_passes = |a: f32| 1.0 - a - 1e-6 >= 0.5;
        assert!(lt128_passes(0.0) && lt128_passes(0.49));
        assert!(!lt128_passes(0.5) && !lt128_passes(1.0));
    }

    #[test]
    fn stage_depth_write_and_depth_func_reach_the_pipeline_key() {
        let lib = library(
            r"
            textures/test/ocean
            {
                {
                    map textures/test/spec.tga
                    blendFunc GL_ONE GL_ONE
                    depthWrite
                }
            }
            textures/test/plain_add
            {
                {
                    map textures/test/spec.tga
                    blendFunc GL_ONE GL_ONE
                }
            }
            textures/test/fan
            {
                {
                    map $lightmap
                    blendFunc GL_DST_COLOR GL_ZERO
                }
                {
                    map textures/test/fan.tga
                    blendFunc GL_ONE GL_ZERO
                }
            }
            textures/test/wall
            {
                { map textures/test/wall.tga }
            }
            textures/test/equal
            {
                {
                    map textures/test/wall.tga
                    depthFunc equal
                }
            }
            ",
        );
        let key = |name: &str| {
            let shader = lib.get(name).expect(name);
            Q3EnhancedKey::from_params(&extract_q3_uniform(
                shader,
                false,
                &RenderSettings::default(),
            ))
        };
        assert!(key("textures/test/ocean").contains(Q3EnhancedKey::DEPTH_WRITE_ON));
        assert!(!key("textures/test/plain_add").contains(Q3EnhancedKey::DEPTH_WRITE_ON));
        assert!(key("textures/test/fan").contains(Q3EnhancedKey::DEPTH_WRITE_OFF));
        let wall = key("textures/test/wall");
        assert!(
            !wall.contains(Q3EnhancedKey::DEPTH_WRITE_ON)
                && !wall.contains(Q3EnhancedKey::DEPTH_WRITE_OFF)
                && !wall.contains(Q3EnhancedKey::DEPTH_EQUAL)
        );
        assert!(key("textures/test/equal").contains(Q3EnhancedKey::DEPTH_EQUAL));

        use bevy::render::render_resource::{
            CompareFunction, DepthBiasState, DepthStencilState, StencilState,
        };
        let mut depth = DepthStencilState {
            format: TextureFormat::Depth32Float,
            depth_write_enabled: Some(false),
            depth_compare: Some(CompareFunction::GreaterEqual),
            stencil: StencilState::default(),
            bias: DepthBiasState::default(),
        };
        apply_q3_depth_state(key("textures/test/ocean"), &mut depth);
        assert_eq!(depth.depth_write_enabled, Some(true));
        apply_q3_depth_state(key("textures/test/equal"), &mut depth);
        assert_eq!(depth.depth_compare, Some(CompareFunction::Equal));
    }

    #[test]
    fn post_light_layers_follow_lightmap_order_and_full_blend_factors() {
        let lib = library(
            r"
            textures/test/screen
            {
                { map textures/test/base.tga }
                {
                    map $lightmap
                    blendFunc filter
                }
                {
                    map textures/test/shine.tga
                    blendFunc GL_ONE GL_ONE_MINUS_SRC_COLOR
                }
            }
            textures/test/glow
            {
                { map textures/test/base.tga }
                {
                    map $lightmap
                    blendFunc filter
                }
                {
                    map textures/test/glow.tga
                    blendFunc add
                }
            }
            textures/test/decal_then_detail
            {
                { map textures/test/base.tga }
                {
                    map $lightmap
                    blendFunc filter
                }
                {
                    map textures/test/decal.tga
                    blendFunc blend
                }
                {
                    map textures/test/detail.tga
                    blendFunc GL_DST_COLOR GL_SRC_COLOR
                }
            }
            textures/test/terrain_detail
            {
                { map textures/test/base.tga }
                {
                    map $lightmap
                    blendFunc filter
                }
                {
                    map textures/test/detail.tga
                    blendFunc GL_DST_COLOR GL_SRC_COLOR
                }
            }
            ",
        );
        let settings = RenderSettings::default();
        let layers = |name: &str| {
            let u = extract_q3_uniform(lib.get(name).expect(name), true, &settings);
            (0..Q3_MAX_STAGE_LAYERS)
                .filter(|&i| (u.layers[i].modes.z & Q3_LAYER_ACTIVE) != 0)
                .map(|i| {
                    (
                        (u.layers[i].modes.z & Q3_LAYER_POST_LIGHT) != 0,
                        (u.stage_ext[i + 1].modes.x & Q3_EXT_POST_BLEND) != 0,
                    )
                })
                .collect::<Vec<_>>()
        };
        // Screen blend: post-light with its `dst` factor honoured (not pure additive).
        assert_eq!(layers("textures/test/screen"), vec![(true, true)]);
        // Plain additive glow keeps the linear accumulation path.
        assert_eq!(layers("textures/test/glow"), vec![(true, false)]);
        // A decal after `$lightmap` is unlit in ET, and the detail after it modulates it.
        assert_eq!(
            layers("textures/test/decal_then_detail"),
            vec![(true, true), (true, true)]
        );
        // Destination-scaling detail commutes with the lightmap: composited before lighting.
        assert_eq!(layers("textures/test/terrain_detail"), vec![(false, false)]);
        assert!(blend_scales_destination(BlendFunc::FILTER));
        assert!(!blend_scales_destination(BlendFunc::BLEND));
        assert!(is_plain_additive(Some(BlendFunc::ADD)));
        assert!(!is_plain_additive(Some(BlendFunc::new(
            BlendFactor::One,
            BlendFactor::OneMinusSrcColor
        ))));
    }

    #[test]
    fn per_fragment_gens_are_flagged_for_base_and_layers() {
        let lib = library(
            r"
            textures/test/gens
            {
                {
                    map textures/test/a.tga
                    rgbGen oneMinusVertex
                    alphaGen lightingSpecular
                }
                {
                    map textures/test/b.tga
                    blendFunc blend
                    alphaGen portal 512
                }
                {
                    map textures/test/c.tga
                    blendFunc blend
                    alphaGen normalzfade 0.8 -0.5 0.5
                }
            }
            ",
        );
        let shader = lib.get("textures/test/gens").expect("gens");
        let u = extract_q3_uniform(shader, false, &RenderSettings::default());
        assert_ne!(u.stage_ext[0].modes.x & Q3_EXT_RGB_ONE_MINUS_VERTEX, 0);
        assert_ne!(u.stage_ext[0].modes.x & Q3_EXT_ALPHA_SPECULAR, 0);
        assert_ne!(u.stage_ext[1].modes.x & Q3_EXT_ALPHA_PORTAL, 0);
        assert_eq!(u.stage_ext[1].gen_params.x, 512.0);
        assert_ne!(u.stage_ext[2].modes.x & Q3_EXT_ALPHA_NORMALZFADE, 0);
        assert_eq!(u.stage_ext[2].gen_params, Vec4::new(0.0, 0.8, -0.5, 0.5));
        // The CPU-baked constant stays neutral; the GPU multiplies the per-fragment term.
        assert_eq!(u.base_color_mod, Vec4::ONE);
        assert_eq!(
            VertexColorEncoding::for_shader(shader, false, 1.0).rgb,
            VertexRgbUse::Tint
        );
    }

    #[test]
    fn name_only_water_stays_opaque_untinted_and_unscrolled() {
        let lib = library(
            r"
            textures/test/water_tower
            {
                { map textures/test/tower.tga }
                {
                    map $lightmap
                    blendFunc filter
                }
            }
            textures/test/glass_shard_wall
            {
                { map textures/test/shards.tga }
            }
            ",
        );
        for preset in [VisualPreset::Classic, VisualPreset::EtGold] {
            let settings = RenderSettings::with_preset(preset);
            for name in [
                "textures/test/water_tower",
                "textures/test/glass_shard_wall",
            ] {
                let shader = lib.get(name).expect(name);
                assert!(!shader.pbr_hint.is_water && !shader.pbr_hint.is_glass);
                let mat = build_test_material(shader, true, &settings);
                assert_eq!(mat.base.alpha_mode, AlphaMode::Opaque, "{name}");
                assert_eq!(mat.base.base_color, Color::WHITE, "{name}");
                let p = &mat.extension.params;
                assert_eq!(p.tc_mod_a.truncate().truncate(), Vec2::ZERO, "{name}");
                assert_eq!(p.flags & (Q3_FLAG_IS_WATER | Q3_FLAG_IS_GLASS), 0, "{name}");
            }
        }
    }

    #[test]
    fn q3_cull_and_alpha_modes_map_accurately() {
        assert_eq!(map_cull_mode(CullMode::Front), (Some(Face::Back), false));
        assert_eq!(map_cull_mode(CullMode::Back), (Some(Face::Front), false));
        assert_eq!(map_cull_mode(CullMode::None), (None, true));

        let mut lib = ShaderLibrary::new();
        lib.add_script(
            r#"
            textures/test/fence
            {
                cull none
                {
                    map textures/test/fence.tga
                    alphaFunc GE128
                }
            }
            textures/test/water_pool
            {
                surfaceparm water
                surfaceparm trans
                {
                    map textures/test/water.tga
                    blendFunc blend
                    tcMod scroll 0.05 0.02
                    tcMod turb 0 0.1 0 0.25
                    rgbGen wave sin 0.8 0.2 0 0.5
                }
            }
            textures/liquids_sd/siwa_water
            {
                surfaceparm trans
                surfaceparm nonsolid
                surfaceparm water
                cull disable
                {
                    map textures/liquids_sd/siwa_water.tga
                    blendFunc blend
                    alphaFunc GE128
                    depthWrite
                    rgbGen identity
                }
            }
            "#,
        );

        let fence = lib.get("textures/test/fence").expect("fence shader");
        assert_eq!(map_alpha_mode(fence), AlphaMode::Mask(0.5));

        let water = lib.get("textures/test/water_pool").expect("water shader");
        assert_eq!(map_alpha_mode(water), AlphaMode::Blend);

        let siwa_water = lib
            .get("textures/liquids_sd/siwa_water")
            .expect("siwa_water shader");
        assert!(siwa_water.pbr_hint.is_water);
        assert_eq!(
            map_alpha_mode(siwa_water),
            AlphaMode::Blend,
            "water combining blendFunc blend + alphaFunc GE128 must stay AlphaMode::Blend"
        );
        let enhanced = RenderSettings::with_preset(VisualPreset::EtGold);
        let siwa_mat = build_test_material(siwa_water, false, &enhanced);
        assert_eq!(siwa_mat.base.alpha_mode, AlphaMode::Blend);
        assert_eq!(siwa_mat.base.specular_transmission, 1.0);
        assert_eq!(siwa_mat.extension.params.flags & Q3_FLAG_ALPHA_MASK, 0);

        let settings = RenderSettings::default();
        let u = extract_q3_uniform(water, true, &settings);
        assert_ne!(u.flags & Q3_FLAG_IS_WATER, 0);
        assert_ne!(u.flags & Q3_FLAG_HAS_TC_TURB, 0);
        assert_ne!(u.flags & Q3_FLAG_HAS_WAVE_RGB, 0);
        assert_ne!(u.flags & Q3_FLAG_HAS_LIGHTMAP, 0);
        assert!(u.is_animated());
        assert!((u.tc_mod_a.x - 0.05).abs() < 1e-5);
        assert_eq!(
            u.rgb_waves[0],
            Vec4::new(
                WaveForm {
                    func: WaveFunc::Sin,
                    base: 0.8,
                    amplitude: 0.2,
                    phase: 0.0,
                    freq: 0.5
                }
                .base,
                0.2,
                0.0,
                0.5
            )
        );
    }

    #[test]
    fn videomap_stages_are_planned_and_marked_animated() {
        let lib = library(
            r#"
            textures/test/tv_screen
            {
                {
                    map textures/test/tv_frame.tga
                }
                {
                    videoMap video/etintro.roq
                    blendFunc add
                }
            }
            "#,
        );
        let tv = lib.get("textures/test/tv_screen").expect("tv shader");
        let plan = plan_stage_layers(tv);
        assert_eq!(plan.layers.len(), 1);
        let layer_anim = Q3StageAnimation::new(plan.layers[0], Vec::new());
        assert!(layer_anim.is_animated());
        assert!(layer_anim.has_video_map());
        assert_eq!(layer_anim.video_map.as_deref(), Some("video/etintro.roq"));
    }

    #[derive(Resource, Default)]
    struct LightmapDebugChurn {
        state_changes: usize,
    }

    #[test]
    fn lightmap_debug_ignores_animated_material_writes_and_strips_new_materials() {
        // #218: animated materials mutate `Assets` every frame; lightmap-only mode must only
        // react to new materials, not re-run its sweep every other frame.
        let lib = library(TERRAIN_SCRIPT);
        let terrain = lib.get("textures/mp_siwa/lmterrain_0to1").expect("terrain");
        let settings = RenderSettings::default();
        let build = |materials: &mut Assets<Q3EnhancedMaterial>| {
            materials.add(build_q3_enhanced_material(Q3MaterialBuildInputs {
                shader: terrain,
                diffuse_texture: Handle::default(),
                normal_texture: None,
                roughness_texture: None,
                height_texture: None,
                diffuse_dims: None,
                has_lightmap: true,
                settings: &settings,
                layer_textures: Default::default(),
            }))
        };

        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<Q3EnhancedMaterial>()
            .insert_resource(crate::ui::DevToolsState {
                lightmaps_only: true,
                ..Default::default()
            })
            .init_resource::<LightmapDebugState>()
            .init_resource::<LightmapDebugChurn>()
            .add_systems(
                Update,
                (
                    // Stand-in for a CPU-animated material (`update_q3_materials_system`).
                    |mut materials: ResMut<Assets<Q3EnhancedMaterial>>| {
                        let ids: Vec<_> = materials.ids().collect();
                        for id in ids {
                            if let Some(mut m) = materials.get_mut(id) {
                                m.extension.params.base_color_mod.x += 0.0;
                            }
                        }
                    },
                    sync_lightmap_debug_system,
                    |state: Res<LightmapDebugState>, mut churn: ResMut<LightmapDebugChurn>| {
                        churn.state_changes += usize::from(state.is_changed());
                    },
                )
                    .chain(),
            );
        let first = build(&mut app.world_mut().resource_mut::<Assets<Q3EnhancedMaterial>>());
        app.update();
        app.update();
        let mats = app.world().resource::<Assets<Q3EnhancedMaterial>>();
        assert!(mats.get(&first).unwrap().base.base_color_texture.is_none());
        let after_enable = app.world().resource::<LightmapDebugChurn>().state_changes;

        for _ in 0..6 {
            app.update();
        }
        assert_eq!(
            app.world().resource::<LightmapDebugChurn>().state_changes,
            after_enable,
            "steady state must not re-run the lightmap sweep"
        );

        // A material created later (map load, remap target) is still stripped.
        let second = build(&mut app.world_mut().resource_mut::<Assets<Q3EnhancedMaterial>>());
        app.update();
        let mats = app.world().resource::<Assets<Q3EnhancedMaterial>>();
        assert!(mats.get(&second).unwrap().base.base_color_texture.is_none());
    }

    #[test]
    fn lightmap_debug_mode_strips_and_restores_albedo_on_lightmapped_materials() {
        let lib = library(TERRAIN_SCRIPT);
        let terrain = lib.get("textures/mp_siwa/lmterrain_0to1").expect("terrain");
        let flame = lib.get("textures/sfx/wilsflame1").expect("flame");
        let settings = RenderSettings::default();

        let mut materials = Assets::<Q3EnhancedMaterial>::default();
        let lm_mat = materials.add(build_q3_enhanced_material(Q3MaterialBuildInputs {
            shader: terrain,
            diffuse_texture: Handle::default(),
            normal_texture: None,
            roughness_texture: None,
            height_texture: None,
            diffuse_dims: None,
            has_lightmap: true,
            settings: &settings,
            layer_textures: Default::default(),
        }));
        let unlit_mat = materials.add(build_q3_enhanced_material(Q3MaterialBuildInputs {
            shader: flame,
            diffuse_texture: Handle::default(),
            normal_texture: None,
            roughness_texture: None,
            height_texture: None,
            diffuse_dims: None,
            has_lightmap: false,
            settings: &settings,
            layer_textures: Default::default(),
        }));

        let mut debug_state = LightmapDebugState::default();
        apply_lightmap_debug_mode(true, &mut debug_state, &mut materials);
        assert!(debug_state.active);
        let lm = materials.get(&lm_mat).expect("lm");
        assert!(lm.base.base_color_texture.is_none());
        assert_eq!(lm.base.base_color, Color::WHITE);
        assert_eq!(lm.extension.params.layers[0].modes.z & Q3_LAYER_ACTIVE, 0);
        // Fullbright/non-lightmapped material is left untouched.
        assert!(
            materials
                .get(&unlit_mat)
                .expect("unlit")
                .base
                .base_color_texture
                .is_some()
        );

        apply_lightmap_debug_mode(false, &mut debug_state, &mut materials);
        assert!(!debug_state.active);
        let restored = materials.get(&lm_mat).expect("lm restored");
        assert!(restored.base.base_color_texture.is_some());
        assert_ne!(
            restored.extension.params.layers[0].modes.z & Q3_LAYER_ACTIVE,
            0
        );
    }

    fn build_test_material(
        shader: &ShaderDef,
        has_lightmap: bool,
        settings: &RenderSettings,
    ) -> Q3EnhancedMaterial {
        build_q3_enhanced_material(Q3MaterialBuildInputs {
            shader,
            diffuse_texture: Handle::default(),
            normal_texture: None,
            roughness_texture: None,
            height_texture: None,
            diffuse_dims: None,
            has_lightmap,
            settings,
            layer_textures: Default::default(),
        })
    }

    fn key_of(material: &Q3EnhancedMaterial) -> Q3EnhancedKey {
        Q3EnhancedKey::from(&material.extension)
    }

    #[test]
    fn specialization_key_selects_lean_permutations() {
        let enhanced = RenderSettings::default();
        let classic = RenderSettings::with_preset(VisualPreset::Classic);

        // Plain lightmapped opaque wall: no shader defs -> no `discard` (full Early-Z).
        let wall = ShaderLibrary::default_for_texture("textures/test/plain");
        let key = key_of(&build_test_material(&wall, true, &enhanced));
        assert_eq!(key, Q3EnhancedKey::default());
        assert_eq!(key.shader_defs().count(), 0);

        // Multi-stage terrain, Classic gamma/SDR grading, water, tcMod, GPU waves and Visual Lab
        // all branch uniformly on `q3` so they share the default pipeline key without triggering
        // extra shader compilations on map open.
        let lib = library(TERRAIN_SCRIPT);
        let terrain = lib.get("textures/mp_siwa/lmterrain_0to1").expect("terrain");
        let terrain_mat = build_test_material(terrain, true, &enhanced);
        assert!(terrain_mat.extension.params.light_params.y > 0.5);
        assert_eq!(key_of(&terrain_mat), Q3EnhancedKey::default());

        let classic_wall = build_test_material(&wall, true, &classic);
        assert_ne!(
            classic_wall.extension.params.flags & (Q3_FLAG_ET_GAMMA_LIGHT | Q3_FLAG_SDR_GRADING),
            0
        );
        assert_eq!(key_of(&classic_wall), Q3EnhancedKey::default());

        // Alpha-tested fences and `AlphaMode::Mask` distanceCull grass already get Bevy's
        // `MAY_DISCARD`, so neither needs `Q3_DISTANCE_CULL`; only a non-masked `distanceCull`
        // surface requests `Q3_DISTANCE_CULL` so plain opaque walls stay `discard`-free.
        let mut fences = ShaderLibrary::new();
        fences.add_script(
            r"
            textures/test/fence
            {
                cull none
                { map textures/test/fence.tga
                  alphaFunc GE128 }
            }
            textures/test/grass
            {
                distanceCull 256 1024 0.49
                { map textures/test/grass.tga
                  alphaFunc GE128 }
            }
            textures/test/opaque_cull
            {
                distanceCull 256 1024 0.49
                { map textures/test/grass.tga }
            }
            textures/test/pool
            {
                surfaceparm water
                surfaceparm trans
                { map textures/test/water.tga
                  blendFunc blend
                  rgbGen wave sin 0.8 0.2 0 0.5 }
            }
            ",
        );
        let fence = fences.get("textures/test/fence").expect("fence");
        assert_eq!(
            key_of(&build_test_material(fence, false, &enhanced)),
            Q3EnhancedKey::default()
        );
        let grass = fences.get("textures/test/grass").expect("grass");
        assert!(grass.distance_cull.is_some());
        let grass_mat = build_test_material(grass, false, &enhanced);
        assert_ne!(grass_mat.extension.params.flags & Q3_FLAG_DISTANCE_CULL, 0);
        assert_ne!(grass_mat.extension.params.flags & Q3_FLAG_ALPHA_MASK, 0);
        assert_eq!(key_of(&grass_mat), Q3EnhancedKey::default());

        let opaque_cull = fences
            .get("textures/test/opaque_cull")
            .expect("opaque_cull");
        let key = key_of(&build_test_material(opaque_cull, false, &enhanced));
        assert!(key.contains(Q3EnhancedKey::DISTANCE_CULL));
        assert_eq!(key.shader_defs().collect::<Vec<_>>(), ["Q3_DISTANCE_CULL"]);

        // Water: uniform flags set, shared pipeline key.
        let pool = fences.get("textures/test/pool").expect("pool");
        let pool_mat = build_test_material(pool, false, &enhanced);
        assert_ne!(pool_mat.extension.params.flags & Q3_FLAG_IS_WATER, 0);
        assert_ne!(pool_mat.extension.params.flags & Q3_FLAG_HAS_TC_MOD, 0);
        assert_ne!(pool_mat.extension.params.wave_funcs, UVec4::ZERO);
        assert_eq!(key_of(&pool_mat), Q3EnhancedKey::default());

        // Visual Lab flags stay in the uniform without splitting pipelines.
        let mut lab = build_test_material(&wall, true, &enhanced);
        lab.extension.params.exp_info.x = Q3_EXP_MICRO_DETAIL;
        assert_eq!(key_of(&lab), Q3EnhancedKey::default());

        // Every shader def is consumed by `q3_enhanced.wgsl`.
        for (_, def) in Q3EnhancedKey::SHADER_DEFS {
            assert!(
                Q3_ENHANCED_SHADER_SOURCE
                    .lines()
                    .any(|l| l.trim_start().starts_with("@if(") && l.contains(def)),
                "{def} unused by q3_enhanced.wgsl"
            );
        }
    }

    #[test]
    fn preset_flags_toggle_sdr_grading_only_for_sdr_presets() {
        let classic = RenderSettings::with_preset(VisualPreset::Classic);
        assert!(classic.sdr_shader_grading());
        assert_ne!(preset_shader_flags(0, &classic) & Q3_FLAG_SDR_GRADING, 0);
        let mut neutral = classic.clone();
        neutral.brightness_graded = false;
        assert_eq!(preset_shader_flags(Q3_FLAG_SDR_GRADING, &neutral), 0);
        let enhanced = RenderSettings::default();
        assert_eq!(preset_shader_flags(Q3_FLAG_SDR_GRADING, &enhanced), 0);
    }

    #[test]
    fn plain_q3_material_shades_like_its_base_and_grades_only_sdr_presets() {
        let base = StandardMaterial {
            base_color: Color::srgb(0.2, 0.4, 0.6),
            alpha_mode: AlphaMode::Mask(0.5),
            perceptual_roughness: 0.85,
            ..default()
        };
        let classic = RenderSettings::with_preset(VisualPreset::Classic);
        let mat = plain_q3_material(base.clone(), &classic);
        assert_eq!(mat.base.base_color, base.base_color);
        assert_eq!(mat.base.alpha_mode, base.alpha_mode);
        assert_eq!(mat.base.perceptual_roughness, base.perceptual_roughness);
        // SDR grading is toggled via uniform flag without splitting shader permutations.
        assert_ne!(mat.extension.params.flags & Q3_FLAG_SDR_GRADING, 0);
        assert_eq!(
            Q3EnhancedKey::from(&mat.extension),
            Q3EnhancedKey::default()
        );
        assert!(q3_receives_lightgrid(&mat));
        assert_ne!(
            mat.extension.params.exp_info.z & Q3_META_IS_DYNAMIC_MODEL,
            0
        );
        assert!(
            !mat.base.fog_enabled,
            "Q3EnhancedMaterial delegates global fog to display-space q3_enhanced.wgsl"
        );
        assert_ne!(mat.extension.params.flags & Q3_FLAG_GLOBAL_FOG, 0);

        let enhanced = plain_q3_material(base, &RenderSettings::default());
        assert_eq!(enhanced.extension.params.flags & Q3_FLAG_SDR_GRADING, 0);
        assert_ne!(enhanced.extension.params.flags & Q3_FLAG_GLOBAL_FOG, 0);
        assert_eq!(Q3EnhancedKey::from(&enhanced.extension).bits, 0);
    }

    #[test]
    fn gpu_waves_match_cpu_wave_evaluation() {
        for func in [
            WaveFunc::Sin,
            WaveFunc::Triangle,
            WaveFunc::Square,
            WaveFunc::Sawtooth,
            WaveFunc::InverseSawtooth,
        ] {
            let wave = WaveForm {
                func,
                base: 0.4,
                amplitude: 0.7,
                phase: 0.13,
                freq: 1.7,
            };
            let (funcs, rgb, alpha) = stage_gpu_waves(RgbGen::Wave(wave), AlphaGen::Wave(wave));
            assert_eq!(funcs & 0xF, gpu_wave_code(func));
            assert_eq!(funcs >> 4, gpu_wave_code(func));
            for step in 0..40 {
                let t = step as f32 * 0.037;
                let cpu = gen_color_mod(RgbGen::Wave(wave), AlphaGen::Wave(wave), t);
                assert!((gpu_wave_reference(funcs & 0xF, rgb, t) - cpu.x).abs() < 1e-4);
                assert!((gpu_wave_reference(funcs >> 4, alpha, t) - cpu.w).abs() < 1e-4);
            }
        }

        // Base and layer waves are uploaded once; only `noise` stays on the CPU.
        let lib = library(TERRAIN_SCRIPT);
        let flame = lib.get("textures/sfx/wilsflame1").expect("flame");
        let u = extract_q3_uniform(flame, false, &RenderSettings::default());
        assert_eq!(u.wave_funcs.x & 0xF, Q3_WAVE_INVERSE_SAWTOOTH);
        assert_eq!(u.wave_funcs.y & 0xF, Q3_WAVE_SIN);
        assert_eq!(u.rgb_waves[1], Vec4::new(0.6, 0.2, 0.0, 0.6));
        let plan = plan_stage_layers(flame);
        let glow = Q3StageAnimation::new(plan.layers[0], Vec::new());
        assert!(glow.has_wave());
        assert!(!glow.has_cpu_wave());
        assert!(
            !glow.is_animated(),
            "GPU waves never mutate the material asset"
        );
        let noise = Q3StageAnimation {
            rgb_gen: RgbGen::Wave(WaveForm {
                func: WaveFunc::Noise,
                base: 0.5,
                amplitude: 0.5,
                phase: 0.0,
                freq: 1.0,
            }),
            ..Q3StageAnimation::default()
        };
        assert!(noise.has_cpu_wave() && noise.is_animated());
        assert_eq!(
            stage_gpu_waves(noise.rgb_gen, noise.alpha_gen).0,
            Q3_WAVE_NONE
        );

        // A wave-only material registers no CPU animation.
        let mut anims = Q3MaterialAnimations::default();
        anims.register(
            &Handle::default(),
            Q3MaterialAnimation {
                base: Q3StageAnimation::default(),
                layers: vec![glow],
            },
        );
        assert!(anims.entries.is_empty());
    }

    /// CPU mirror of `q3_srgb_encode` in `q3_enhanced.wgsl`.
    fn srgb_encode(c: Vec3) -> Vec3 {
        Vec3::from_array(c.max(Vec3::ZERO).to_array().map(|x| {
            if x <= 0.003_130_8 {
                x * 12.92
            } else {
                1.055 * x.powf(1.0 / 2.4) - 0.055
            }
        }))
    }

    /// CPU mirror of `q3_srgb_decode` in `q3_enhanced.wgsl`.
    fn srgb_decode(c: Vec3) -> Vec3 {
        Vec3::from_array(c.max(Vec3::ZERO).to_array().map(|x| {
            if x <= 0.040_45 {
                x / 12.92
            } else {
                ((x + 0.055) / 1.055).powf(2.4)
            }
        }))
    }

    #[test]
    fn single_gamma_encode_composite_matches_per_layer_round_trip() {
        use etgold_shader::eval::apply_blend;

        let funcs = [
            BlendFunc {
                src: BlendFactor::SrcAlpha,
                dst: BlendFactor::OneMinusSrcAlpha,
            },
            BlendFunc {
                src: BlendFactor::DstColor,
                dst: BlendFactor::SrcColor,
            },
            BlendFunc {
                src: BlendFactor::DstColor,
                dst: BlendFactor::Zero,
            },
            BlendFunc {
                src: BlendFactor::OneMinusDstColor,
                dst: BlendFactor::One,
            },
        ];
        let samples = [0.0_f32, 0.002, 0.03, 0.18, 0.5, 0.77, 1.0];
        for (i, &a) in samples.iter().enumerate() {
            for (j, &b) in samples.iter().enumerate() {
                let base = Vec4::new(a, b, samples[(i + j) % samples.len()], 0.8);
                let srcs = [
                    Vec4::new(b, a, 0.4, samples[j]),
                    Vec4::new(0.9, b, a, 1.0),
                    Vec4::new(a * 0.5, 0.25, b, 0.3),
                    Vec4::new(0.1, a, 0.6, 0.7),
                ];

                // Old shader: encode dst + src, blend, decode on every layer.
                let mut old = base;
                for (func, src) in funcs.iter().zip(srcs) {
                    let src_g = srgb_encode(src.truncate()).extend(src.w);
                    let dst_g = srgb_encode(old.truncate()).extend(old.w);
                    let blended = apply_blend(Some(*func), src_g, dst_g);
                    old = srgb_decode(blended.truncate()).extend(old.w);
                }

                // New shader: encode the composite once, stay in gamma, decode once.
                let mut g = srgb_encode(base.truncate()).extend(base.w);
                for (func, src) in funcs.iter().zip(srcs) {
                    let src_g = srgb_encode(src.truncate()).extend(src.w);
                    g = apply_blend(Some(*func), src_g, g).truncate().extend(g.w);
                }
                let new = srgb_decode(g.truncate()).extend(g.w);
                assert!(
                    (old - new).abs().max_element() < 1e-4,
                    "base {base:?}: old {old:?} new {new:?}"
                );
                // Classic reuses the gamma composite instead of re-encoding the decoded one.
                assert!(
                    (srgb_encode(new.truncate()) - g.truncate())
                        .abs()
                        .max_element()
                        < 1e-4
                );
            }
        }
    }

    #[test]
    fn model_material_cache_shares_templates_variants_and_placeholder() {
        let settings = RenderSettings::default();
        let lib = library(
            r"
            models/test/body
            {
                { map models/test/body.tga
                  rgbGen lightingDiffuse }
            }
            ",
        );
        let body = lib.get("models/test/body").expect("body");
        let flames = library(TERRAIN_SCRIPT);
        let flame = flames.get("textures/sfx/wilsflame1").expect("flame");

        let mut q3 = Assets::<Q3EnhancedMaterial>::default();
        let mut std_mats = Assets::<StandardMaterial>::default();
        let mut meshes = Assets::<Mesh>::default();
        let mut anims = Q3MaterialAnimations::default();
        let mut cache = ModelMaterialCache::default();

        // Templates are shared across models / LODs (case-insensitive shader names).
        let template = q3.add(build_test_material(body, false, &settings));
        cache.insert_q3_template("models/test/body", template.clone());
        assert_eq!(
            cache.q3_template("Models\\Test\\Body "),
            Some(template.clone())
        );
        assert!(cache.q3_template("models/test/head").is_none());

        // Instances in the same lightgrid bucket share one variant handle.
        let warm = Color::srgb(0.8, 0.6, 0.4);
        let key = LightgridVariantKey::flat(warm);
        let a = cache.q3_variant(&template, key, &mut q3, &mut anims);
        let b = cache.q3_variant(
            &template,
            LightgridVariantKey::flat(Color::srgb(0.805, 0.6, 0.4)),
            &mut q3,
            &mut anims,
        );
        assert_eq!(a, b);
        assert_ne!(a, template);
        let dark = cache.q3_variant(
            &template,
            LightgridVariantKey::flat(Color::srgb(0.1, 0.1, 0.1)),
            &mut q3,
            &mut anims,
        );
        assert_ne!(a, dark);
        assert_eq!(q3.len(), 3);
        assert_eq!(cache.variant_count(), 2);
        // Variant albedo is the template tint times the bucket centre; template untouched.
        let expected = super::super::lighting::multiply_srgb_colors(
            Color::WHITE,
            key.flat_tint().expect("flat"),
        );
        assert_eq!(q3.get(&a).expect("variant").base.base_color, expected);
        assert_eq!(
            q3.get(&template).expect("template").base.base_color,
            Color::WHITE
        );

        // Directional (Visual Lab #189) keys are deterministic and enable the shading flag.
        let dir_key = LightgridVariantKey::directional(
            Vec3::new(0.2, 0.25, 0.3),
            Vec3::new(0.9, 0.8, 0.6),
            Vec3::new(0.3, 0.9, 0.1),
        );
        assert_eq!(
            dir_key,
            LightgridVariantKey::directional(
                Vec3::new(0.2, 0.25, 0.3),
                Vec3::new(0.9, 0.8, 0.6),
                Vec3::new(0.3, 0.9, 0.1),
            )
        );
        let lit = cache.q3_variant(&template, dir_key, &mut q3, &mut anims);
        let lit_mat = q3.get(&lit).expect("directional variant");
        assert_ne!(
            lit_mat.extension.params.exp_info.x & Q3_EXP_DIR_LIGHTGRID,
            0
        );
        assert!((lit_mat.extension.params.exp_lg_directed.x - 0.9).abs() < 1e-2);

        // Additive / fullbright templates are never cloned.
        let glow = q3.add(build_test_material(flame, false, &settings));
        assert_eq!(cache.q3_variant(&glow, key, &mut q3, &mut anims), glow);

        // Standard materials follow the same sharing rules.
        let std_template = std_mats.add(StandardMaterial::default());
        cache.insert_standard_template("models/test/skin.tga", std_template.clone());
        let s1 = cache.standard_variant(&std_template, key, &mut std_mats);
        let s2 = cache.standard_variant(&std_template, key, &mut std_mats);
        assert_eq!(s1, s2);
        assert_eq!(std_mats.len(), 2);

        // One shared placeholder for every missing model.
        let p1 = cache.placeholder(&mut meshes, &mut std_mats);
        let p2 = cache.placeholder(&mut meshes, &mut std_mats);
        assert_eq!(p1, p2);
        assert_eq!(meshes.len(), 1);

        // Variants nobody references any more are pruned; referenced ones survive.
        drop((b, dark, lit, s2));
        cache.prune_unused_variants();
        assert_eq!(
            cache.variant_count(),
            2,
            "`a` and `s1` are still referenced"
        );
        drop((a, s1));
        cache.prune_unused_variants();
        assert_eq!(cache.variant_count(), 0);
        assert_eq!(cache.template_count(), 2);
        cache.clear();
        assert_eq!(cache.template_count(), 0);
    }

    #[test]
    fn model_material_cache_auto_prunes_unused_variants_at_soft_limit() {
        let mut std_mats = Assets::<StandardMaterial>::default();
        let mut cache = ModelMaterialCache::default();
        let template = std_mats.add(StandardMaterial::default());
        cache.insert_standard_template("models/test/crate.tga", template.clone());

        // Populate slightly past `VARIANT_SOFT_LIMIT` while dropping returned handles immediately.
        let total = ModelMaterialCache::VARIANT_SOFT_LIMIT + 16;
        for i in 0..total {
            let r = ((i % 32) as f32) / 31.0;
            let g = (((i / 32) % 32) as f32) / 31.0;
            let b = (((i / 1024) % 32) as f32) / 31.0;
            let _ = cache.standard_variant(
                &template,
                LightgridVariantKey::flat(Color::srgb(r, g, b)),
                &mut std_mats,
            );
        }
        assert!(
            cache.variant_count() <= 32,
            "auto-prune should drop unreferenced variants at soft limit; got {}",
            cache.variant_count()
        );
    }

    #[test]
    fn radar_puddle_and_opaque_trans_road_render_opaque_and_composite_specular_before_mask() {
        let lib = library(
            r#"
            textures/radar/road
            {
                surfaceparm trans
                implicitMap textures/temperate_sd/dirt_m03icmp_brown.tga
            }
            textures/radar/road_puddle1
            {
                surfaceparm trans
                surfaceparm splash
                {
                    map textures/effects/envmap_radar.tga
                    rgbGen identity
                    tcMod scale 0.5 0.5
                    tcGen environment
                }
                {
                    map textures/liquids_sd/puddle_specular.tga
                    rgbGen identity
                    tcMod scale 2 2
                    blendFunc GL_SRC_ALPHA GL_ONE
                    tcGen environment
                }
                {
                    map textures/temperate_sd/road_puddle1.tga
                    blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
                    rgbGen identity
                }
                {
                    map $lightmap
                    blendFunc GL_DST_COLOR GL_ZERO
                    rgbGen identity
                }
            }
            "#,
        );
        let settings = RenderSettings::default();
        let road = lib.get("textures/radar/road").expect("road");
        assert_eq!(
            map_alpha_mode(road),
            AlphaMode::Opaque,
            "surfaceparm trans with implicitMap must stay opaque"
        );

        let puddle = lib.get("textures/radar/road_puddle1").expect("puddle");
        assert!(!puddle.pbr_hint.is_water);
        assert!(
            !puddle.pbr_hint.is_emissive,
            "pre-mask additive specular puddle must not be classified as emissive (#2)"
        );
        assert_eq!(map_alpha_mode(puddle), AlphaMode::Opaque);
        let puddle_mat = build_test_material(puddle, true, &settings);
        assert_eq!(
            puddle_mat.base.emissive,
            LinearRgba::BLACK,
            "pre-mask additive specular puddle must have zero emissive radiance (#2)"
        );
        assert!(
            puddle_mat.base.emissive_texture.is_none(),
            "pre-mask additive specular puddle must not bind Stage 0 as emissive_texture (#2)"
        );
        let u = extract_q3_uniform(puddle, true, &settings);
        assert_eq!(u.flags & Q3_FLAG_IS_WATER, 0);
        assert_eq!(u.light_params.y, 2.0);
        // Layer 0 (`puddle_specular`) precedes the opaque road mask and `$lightmap`, so it must
        // composite in albedo space (NOT post-light on top of the dry road edges).
        assert_eq!(u.layers[0].modes.z & Q3_LAYER_POST_LIGHT, 0);
        assert_ne!(u.layers[0].modes.z & Q3_LAYER_ACTIVE, 0);
        assert_ne!(u.layers[1].modes.z & Q3_LAYER_ACTIVE, 0);
    }

    const FOG_SCRIPT: &str = r#"
        textures/test/fog_canal
        {
            surfaceparm fog
            surfaceparm trans
            surfaceparm nonsolid
            fogparms ( 0.2 0.3 0.4 ) 512
        }
        textures/test/fog_bare
        {
            surfaceparm fog
            fogparms ( 0.2 0.3 0.4 ) 512
        }
        textures/test/wall
        {
            {
                map $lightmap
                rgbGen identity
            }
            {
                map textures/test/wall.tga
                blendFunc GL_DST_COLOR GL_ZERO
                rgbGen identity
            }
        }
        textures/test/nofog_wall
        {
            nofog
            {
                map textures/test/wall.tga
            }
        }
        textures/test/nofog_water
        {
            nofog
            surfaceparm trans
            {
                map textures/test/water.tga
                fog on
            }
            {
                map textures/test/detail.tga
                blendFunc GL_DST_COLOR GL_ONE
            }
        }
        textures/test/glow
        {
            {
                map textures/test/glow.tga
                blendFunc add
            }
        }
        textures/test/glass
        {
            sort additive
            {
                map textures/test/glass.tga
                blendFunc blend
            }
        }
    "#;

    fn canal_volume() -> Q3FogVolumeUniform {
        // 512-deep water fog brush `-256..256` x/y, `-512..0` z with its top side visible.
        Q3FogVolumeUniform::from_volume(&super::super::fog::FogVolume {
            mins: Vec3::new(-256.0, -256.0, -512.0),
            maxs: Vec3::new(256.0, 256.0, 0.0),
            spec: super::super::fog::FogSpec::from_fog_parms(&etgold_shader::FogParms {
                color: Vec3::new(0.2, 0.3, 0.4),
                depth_for_opaque: 512.0,
            })
            .unwrap(),
            parms: etgold_shader::FogParms {
                color: Vec3::new(0.2, 0.3, 0.4),
                depth_for_opaque: 512.0,
            },
            surface: Some(Vec4::new(0.0, 0.0, 1.0, 0.0)),
        })
    }

    #[test]
    fn fog_image_matches_et_fog_texture() {
        // `R_CreateFogImage`: column 0 transparent, column 15 opaque, else 270 * s * t.
        assert_eq!(fog_image_texel(0, 15), 0.0);
        assert_eq!(fog_image_texel(15, 0), 1.0);
        assert_eq!(fog_image_texel(8, 8), (270.0_f32 * 0.25).floor() / 255.0);
        assert_eq!(fog_image_texel(14, 15), 221.0 / 255.0);
        // Clamped bilinear lookup: transparent at the eye, opaque past depthForOpaque.
        assert_eq!(fog_image_alpha(0.0, 1.0), 0.0);
        assert_eq!(fog_image_alpha(2.0, 0.0), 1.0);
        let mid = fog_image_alpha(0.5, 0.5);
        assert!(mid > 0.2 && mid < 0.35, "{mid}");
        // Monotonic in distance and depth.
        assert!(fog_image_alpha(0.6, 0.5) > mid && fog_image_alpha(0.5, 0.6) > mid);
    }

    #[test]
    fn brush_fog_projects_volume_onto_surfaces_seen_from_outside() {
        let vol = canal_volume();
        assert_eq!(vol.mins.w, 1.0 / 512.0);
        assert_eq!(vol.maxs.w, 1.0);
        let vols = [vol];
        // Viewer above the water looking straight down.
        let eye = Vec3::new(0.0, 0.0, 256.0);
        let down = Vec3::NEG_Z;
        // The fog surface itself carries no fog (`t = 0`).
        assert_eq!(brush_fog(&vols, Vec3::new(0.0, 0.0, 0.0), eye, down).w, 0.0);
        // Deeper geometry fogs more; everything is tinted with the fog colour.
        let shallow = brush_fog(&vols, Vec3::new(0.0, 0.0, -64.0), eye, down);
        let deep = brush_fog(&vols, Vec3::new(0.0, 0.0, -384.0), eye, down);
        assert!(shallow.w > 0.0 && deep.w > shallow.w, "{shallow} {deep}");
        assert!((deep.truncate() - Vec3::new(0.2, 0.3, 0.4)).length() < 1e-6);
        // Outside every volume: untouched.
        assert_eq!(
            brush_fog(&vols, Vec3::new(0.0, 900.0, -64.0), eye, down).w,
            0.0
        );
        // Viewer inside the volume: the camera fog (`render/fog.rs`) handles it.
        let inside = Vec3::new(0.0, 0.0, -100.0);
        assert_eq!(
            brush_fog(&vols, Vec3::new(0.0, 0.0, -300.0), inside, down).w,
            0.0
        );
        // Surface-less volumes fog by distance only (`eyeT = 1`).
        let mut bare = vol;
        bare.maxs.w = 0.0;
        let eye_side = Vec3::new(-600.0, 0.0, -200.0);
        let far = brush_fog(&[bare], Vec3::new(200.0, 0.0, -200.0), eye_side, Vec3::X);
        let near = brush_fog(&[bare], Vec3::new(-250.0, 0.0, -200.0), eye_side, Vec3::X);
        assert!(far.w > near.w && near.w > 0.0, "{near} {far}");
    }

    #[test]
    fn fog_pass_and_per_stage_fog_follow_et_shader_rules() {
        let lib = library(FOG_SCRIPT);
        let get = |n: &str| lib.get(n).unwrap_or_else(|| panic!("{n}"));
        // Opaque world surfaces and the fog shader itself get the brush fog pass.
        assert!(receives_fog_pass(get("textures/test/wall")));
        assert!(receives_fog_pass(get("textures/test/fog_canal")));
        // The fog brush's own stageless surfaces only carry the fog pass.
        for fog_name in ["textures/test/fog_canal", "textures/test/fog_bare"] {
            let fog_def = get(fog_name);
            assert!(is_fog_only_shader(fog_def));
            assert_eq!(map_alpha_mode(fog_def), AlphaMode::Blend);
            assert!(material_is_unlit(fog_def, false));
            assert!(material_is_unlit(fog_def, true));
            assert!(!shader_uses_lightmap(fog_def));
        }
        let canal = build_test_material(
            get("textures/test/fog_canal"),
            false,
            &RenderSettings::default(),
        );
        assert_ne!(canal.extension.params.flags & Q3_FLAG_FOG_ONLY, 0);
        assert_eq!(canal.base.alpha_mode, AlphaMode::Blend);
        assert_eq!(canal.base.base_color.alpha(), 0.0);
        assert!(!is_fog_only_shader(get("textures/test/wall")));
        // `nofog`, additive and translucent sorts past `seeThrough` do not.
        assert!(!receives_fog_pass(get("textures/test/nofog_wall")));
        assert!(!receives_fog_pass(get("textures/test/glow")));
        assert!(!receives_fog_pass(get("textures/test/glass")));
        let settings = RenderSettings::with_preset(VisualPreset::Classic);
        let wall = build_test_material(get("textures/test/wall"), true, &settings);
        assert_ne!(wall.extension.params.flags & Q3_FLAG_FOG_PASS, 0);
        assert_eq!(wall.extension.params.fog_info.x, 0);
        assert_eq!(key_of(&wall), Q3EnhancedKey::default());

        // Global (distance) fog: `nofog` shaders are fogged only through `fog on` stages,
        // routed through `Q3_FLAG_GLOBAL_FOG` with Bevy's `fog_enabled` disabled (#1).
        assert!(shader_uses_global_fog(get("textures/test/wall")));
        assert!(!shader_uses_global_fog(get("textures/test/nofog_wall")));
        assert!(shader_uses_global_fog(get("textures/test/nofog_water")));
        assert!(!wall.base.fog_enabled);
        assert_ne!(wall.extension.params.flags & Q3_FLAG_GLOBAL_FOG, 0);
        let water = build_test_material(get("textures/test/nofog_water"), false, &settings);
        assert!(!water.base.fog_enabled);
        assert_ne!(water.extension.params.flags & Q3_FLAG_GLOBAL_FOG, 0);
        let nofog = build_test_material(get("textures/test/nofog_wall"), false, &settings);
        assert!(!nofog.base.fog_enabled);
        assert_eq!(nofog.extension.params.flags & Q3_FLAG_GLOBAL_FOG, 0);
        let fog_only_mat = build_test_material(get("textures/test/fog_canal"), false, &settings);
        assert!(!fog_only_mat.base.fog_enabled);
        assert_eq!(fog_only_mat.extension.params.flags & Q3_FLAG_GLOBAL_FOG, 0);
    }

    #[test]
    fn shared_uniforms_sync_fog_volumes_and_overbright_into_materials() {
        use super::super::fog::GlobalFogState;
        use super::super::image_quality::RenderCvarState;
        let lib = library(FOG_SCRIPT);
        let settings = RenderSettings::with_preset(VisualPreset::Classic);
        let mut materials = Assets::<Q3EnhancedMaterial>::default();
        let wall = materials.add(build_test_material(
            lib.get("textures/test/wall").unwrap(),
            true,
            &settings,
        ));
        let glow = materials.add(build_test_material(
            lib.get("textures/test/glow").unwrap(),
            false,
            &settings,
        ));
        let mut sync = Q3SharedUniformSync::default();
        let mut fog = GlobalFogState::default();
        let mut cvars = RenderCvarState::default();

        // Stock: nothing to project, no overbright.
        sync_shared_uniforms(&mut sync, Some(&fog), Some(&cvars), &mut materials);
        for id in [wall.id(), glow.id()] {
            let p = &materials.get(id).unwrap().extension.params;
            assert_eq!(p.fog_info, UVec4::ZERO);
            assert_eq!(p.light_params.z, 0.0);
        }

        let vol = canal_volume();
        fog.volumes = vec![super::super::fog::FogVolume {
            mins: vol.mins.truncate(),
            maxs: vol.maxs.truncate(),
            spec: super::super::fog::FogSpec::from_fog_parms(&etgold_shader::FogParms {
                color: Vec3::new(0.2, 0.3, 0.4),
                depth_for_opaque: 512.0,
            })
            .unwrap(),
            parms: etgold_shader::FogParms {
                color: Vec3::new(0.2, 0.3, 0.4),
                depth_for_opaque: 512.0,
            },
            surface: Some(vol.surface),
        }];
        cvars.brightness.overbright_bits = 1;
        sync_shared_uniforms(&mut sync, Some(&fog), Some(&cvars), &mut materials);
        let w = materials.get(wall.id()).unwrap();
        assert_eq!(w.extension.params.fog_info.x, 1);
        assert_eq!(w.extension.params.fog_volumes[0], vol);
        assert_eq!(w.extension.params.light_params.z, 1.0);
        assert_eq!(key_of(w), Q3EnhancedKey::default());
        let g = materials.get(glow.id()).unwrap();
        assert_eq!(
            g.extension.params.fog_info,
            UVec4::ZERO,
            "additive: no fog pass"
        );
        assert_eq!(key_of(g), Q3EnhancedKey::default());

        // Materials created later (models, remap targets) pick the shared values up.
        let late = materials.add(build_test_material(
            lib.get("textures/test/wall").unwrap(),
            false,
            &settings,
        ));
        sync_shared_uniforms(&mut sync, Some(&fog), Some(&cvars), &mut materials);
        assert_eq!(
            materials
                .get(late.id())
                .unwrap()
                .extension
                .params
                .fog_info
                .x,
            1
        );

        // `r_wolffog 0` drops the projection (`RB_FogPass`).
        cvars.wolf_fog = false;
        sync_shared_uniforms(&mut sync, Some(&fog), Some(&cvars), &mut materials);
        assert_eq!(
            materials.get(wall.id()).unwrap().extension.params.fog_info,
            UVec4::ZERO
        );
        cvars.wolf_fog = true;

        // Back to a map without fog volumes.
        fog.volumes.clear();
        cvars.brightness.overbright_bits = 0;
        sync_shared_uniforms(&mut sync, Some(&fog), Some(&cvars), &mut materials);
        let w = materials.get(wall.id()).unwrap();
        assert_eq!(w.extension.params.fog_info, UVec4::ZERO);
        assert_eq!(w.extension.params.light_params.z, 0.0);
        assert_eq!(key_of(w), Q3EnhancedKey::default());
    }

    #[test]
    fn sync_shared_uniforms_skips_scan_on_steady_state_frames() {
        use super::super::fog::GlobalFogState;
        use super::super::image_quality::RenderCvarState;
        let lib = library(FOG_SCRIPT);
        let settings = RenderSettings::with_preset(VisualPreset::Classic);
        let mut materials = Assets::<Q3EnhancedMaterial>::default();
        let mat = materials.add(build_test_material(
            lib.get("textures/test/wall").unwrap(),
            true,
            &settings,
        ));
        let vol = canal_volume();
        let mut fog = GlobalFogState::default();
        fog.volumes.push(super::super::fog::FogVolume {
            mins: vol.mins.truncate(),
            maxs: vol.maxs.truncate(),
            spec: super::super::fog::FogSpec::from_fog_parms(&etgold_shader::FogParms {
                color: Vec3::new(0.2, 0.3, 0.4),
                depth_for_opaque: 512.0,
            })
            .unwrap(),
            parms: etgold_shader::FogParms {
                color: Vec3::new(0.2, 0.3, 0.4),
                depth_for_opaque: 512.0,
            },
            surface: Some(vol.surface),
        });
        let mut cvars = RenderCvarState::default();
        cvars.brightness.overbright_bits = 1;
        let mut sync = Q3SharedUniformSync::default();

        // First call initializes and applies uniforms.
        assert!(sync_shared_uniforms_inner(
            &mut sync,
            Some(&fog),
            Some(&cvars),
            true,
            true,
            &mut materials,
        ));
        assert_eq!(
            materials.get(mat.id()).unwrap().extension.params.fog_info.x,
            1
        );

        // Steady-state frame with unchanged fog, cvars, and materials skips the full scan.
        assert!(!sync_shared_uniforms_inner(
            &mut sync,
            Some(&fog),
            Some(&cvars),
            false,
            false,
            &mut materials,
        ));

        // Adding a late material triggers a scan even when inputs didn't change.
        let late = materials.add(build_test_material(
            lib.get("textures/test/wall").unwrap(),
            true,
            &settings,
        ));
        assert!(sync_shared_uniforms_inner(
            &mut sync,
            Some(&fog),
            Some(&cvars),
            false,
            true,
            &mut materials,
        ));
        assert_eq!(
            materials
                .get(late.id())
                .unwrap()
                .extension
                .params
                .fog_info
                .x,
            1
        );
    }

    #[test]
    fn entity_colour_stages_read_the_instance_mesh_tag() {
        let lib = library(
            r#"
            bullet1
            {
                cull disable
                sort additive
                {
                    map models/weaphits/bullet1.tga
                    blendfunc GL_ONE GL_ONE
                    rgbGen oneMinusEntity
                }
                {
                    map models/weaphits/bullet2.tga
                    blendfunc GL_ONE GL_ONE
                    rgbGen entity
                    alphaGen entity
                }
            }
            "#,
        );
        let bullet = lib.get("bullet1").expect("bullet1");
        let u = extract_q3_uniform(bullet, false, &RenderSettings::default());
        assert_ne!(u.stage_ext[0].modes.x & Q3_EXT_RGB_ONE_MINUS_ENTITY, 0);
        assert_ne!(u.stage_ext[1].modes.x & Q3_EXT_RGB_ENTITY, 0);
        assert_ne!(u.stage_ext[1].modes.x & Q3_EXT_ALPHA_ENTITY, 0);
        // The CPU terms are neutral: the shader multiplies the entity colour itself.
        assert_eq!(u.base_color_mod, Vec4::ONE);
        assert_eq!(u.layers[0].color, Vec4::ONE);
        assert_eq!(Q3EnhancedKey::from_params(&u), Q3EnhancedKey::default());
        // Untagged meshes read opaque white (the previous assumption).
        assert_eq!(entity_color_from_mesh_tag(0), Vec4::ONE);
        let tag = entity_color_mesh_tag([255, 128, 0, 64]);
        let c = entity_color_from_mesh_tag(tag.value);
        assert!((c - Vec4::new(1.0, 128.0 / 255.0, 0.0, 64.0 / 255.0)).length() < 1e-6);
        // Shaders without entity terms leave entity flags clear.
        let wall = library(FOG_SCRIPT);
        let w = extract_q3_uniform(
            wall.get("textures/test/wall").unwrap(),
            true,
            &RenderSettings::default(),
        );
        assert_eq!(w.stage_ext[0].modes.x & Q3_EXT_ENTITY_MASK, 0);
    }

    #[test]
    fn nodraw_key_disables_every_pass() {
        let mut material =
            plain_q3_material(StandardMaterial::default(), &RenderSettings::default());
        material.extension.params.flags |= Q3_FLAG_NODRAW;
        let key = key_of(&material);
        assert!(key.contains(Q3EnhancedKey::NODRAW));
        let mut descriptor = RenderPipelineDescriptor {
            depth_stencil: Some(bevy::render::render_resource::DepthStencilState {
                format: TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(CompareFunction::GreaterEqual),
                stencil: default(),
                bias: default(),
            }),
            ..default()
        };
        apply_q3_nodraw_state(&mut descriptor);
        let depth = descriptor.depth_stencil.expect("depth");
        assert_eq!(depth.depth_compare, Some(CompareFunction::Never));
        assert_eq!(depth.depth_write_enabled, Some(false));
    }

    #[test]
    fn wgsl_mirrors_new_flags_and_uniform_tail() {
        for (name, value) in [
            ("Q3_FLAG_FOG_PASS", Q3_FLAG_FOG_PASS),
            ("Q3_FLAG_FOG_ONLY", Q3_FLAG_FOG_ONLY),
            ("Q3_FLAG_ADDITIVE_FOG", Q3_FLAG_ADDITIVE_FOG),
            ("Q3_FLAG_LAYER_COVERAGE", Q3_FLAG_LAYER_COVERAGE),
            ("Q3_FLAG_GLOBAL_FOG", Q3_FLAG_GLOBAL_FOG),
            ("Q3_EXT_RGB_ENTITY", Q3_EXT_RGB_ENTITY),
            ("Q3_EXT_RGB_ONE_MINUS_ENTITY", Q3_EXT_RGB_ONE_MINUS_ENTITY),
            ("Q3_EXT_ALPHA_ENTITY", Q3_EXT_ALPHA_ENTITY),
            (
                "Q3_EXT_ALPHA_ONE_MINUS_ENTITY",
                Q3_EXT_ALPHA_ONE_MINUS_ENTITY,
            ),
            ("Q3_EXT_CLAMPMAP", Q3_EXT_CLAMPMAP),
        ] {
            let decl = format!("const {name}: u32 = 1u << {}u;", value.trailing_zeros());
            assert!(Q3_ENHANCED_SHADER_SOURCE.contains(&decl), "{decl}");
        }
        assert!(Q3_ENHANCED_SHADER_SOURCE.contains(&format!(
            "fog_volumes: array<Q3FogVolume, {Q3_MAX_FOG_VOLUMES}>,"
        )));
        // The uniform tail order matches `Q3EnhancedUniform`.
        let ext = Q3_ENHANCED_SHADER_SOURCE
            .find("stage_ext: array<Q3StageExt, 4>,")
            .expect("stage_ext");
        let info = Q3_ENHANCED_SHADER_SOURCE
            .find("fog_info: vec4<u32>,")
            .expect("fog_info");
        assert!(ext < info);
        // The material is its own prepass shader (LT128 / tcMod cutouts in depth and shadows).
        assert!(matches!(
            <Q3EnhancedExtension as MaterialExtension>::prepass_fragment_shader(),
            ShaderRef::Handle(h) if h == Q3_ENHANCED_SHADER_HANDLE
        ));
        assert!(Q3_ENHANCED_SHADER_SOURCE.contains("fn q3_prepass_alpha_discard("));
        assert!(!Q3_ENHANCED_SHADER_SOURCE.contains("wave_params"));
        assert!(!Q3_ENHANCED_SHADER_SOURCE.contains("sort_key"));
    }

    #[test]
    fn shader_anim_map_and_tc_mod_clocks_resist_long_uptime_drift_and_extreme_rates() {
        // `anim_map_frame_f64` advances identically after 1.0 s accumulated at 60 / 240 / 360 FPS.
        let frame_after = |fps: u32, duration_sec: f64| -> usize {
            let mut t = 0.0_f64;
            let steps = (duration_sec * f64::from(fps)).round() as u32;
            let dt = duration_sec / f64::from(steps);
            for _ in 0..steps {
                t += dt;
            }
            anim_map_frame_f64(t, 10.0, 4)
        };
        // At t = 1.35 s with 10 fps and 4 frames: floor(13.5) % 4 = 1.
        assert_eq!(frame_after(60, 1.35), 1);
        assert_eq!(frame_after(240, 1.35), 1);
        assert_eq!(frame_after(360, 1.35), 1);

        // Long uptime (100,000 s): modular wrapping in `f64` stays exact without f32 drift.
        assert_eq!(anim_map_frame_f64(100_000.0 + 0.05, 10.0, 4), 0);
        assert_eq!(anim_map_frame_f64(100_000.0 + 0.15, 10.0, 4), 1);
        assert_eq!(anim_map_frame_f64(100_000.0 + 0.25, 10.0, 4), 2);
        assert_eq!(anim_map_frame_f64(100_000.0 + 0.35, 10.0, 4), 3);

        // Zero, negative, NaN, and infinite frequencies / timestamps safely return frame 0.
        for bad_freq in [0.0, -5.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(anim_map_frame_f64(1.25, bad_freq, 4), 0);
        }
        for bad_time in [-1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(anim_map_frame_f64(bad_time, 10.0, 4), 0);
        }

        // `wrap_shader_clock_f32` wraps seamlessly at 3600 s and guards non-finite clocks.
        assert_eq!(wrap_shader_clock_f32(f64::NAN), 0.0);
        assert_eq!(wrap_shader_clock_f32(-5.0), 0.0);
        let w0 = wrap_shader_clock_f32(360_000.0 + 0.25);
        let w1 = wrap_shader_clock_f32(360_000.0 + 0.25 + (1.0 / 360.0));
        assert!((w0 - 0.25).abs() < 1e-5);
        assert!((w1 - w0 - (1.0 / 360.0)).abs() < 1e-5);

        // Extreme and non-finite `tcMod` rates from untrusted community shaders are clamped finite.
        let mut stage = ShaderStage::default();
        stage.tc_mods.push(TcMod::Scroll {
            s: 1e9,
            t: f32::NAN,
        });
        stage.tc_mods.push(TcMod::Rotate(1e9));
        stage.tc_mods.push(TcMod::Turb {
            base: 0.0,
            amplitude: 1e6,
            phase: f32::NAN,
            freq: 1e9,
        });
        stage.tc_mods.push(TcMod::Stretch(WaveForm {
            func: WaveFunc::Sin,
            base: f32::NAN,
            amplitude: f32::INFINITY,
            phase: f32::NAN,
            freq: 1e9,
        }));
        let (mat, offset, anim) = stage_tc_params(&stage);
        assert!(mat.is_finite() && offset.is_finite() && anim.is_finite());
        assert_eq!(offset.z, MAX_TCMOD_SCROLL_RATE);
        assert_eq!(offset.w, 0.0);
        assert!((anim.x - MAX_TCMOD_ROTATE_DEG_PER_SEC.to_radians()).abs() < 1e-4);
        assert_eq!(anim.y, MAX_TCMOD_TURB_AMP);
        assert_eq!(anim.z, MAX_TCMOD_TURB_FREQ);
        assert_eq!(anim.w, 0.0);
        let ext = build_stage_ext(&stage);
        assert!(ext.tc_stretch.is_finite());
        assert_eq!(ext.tc_stretch.w, MAX_TCMOD_WAVE_FREQ);
    }

    #[test]
    fn additive_beams_use_black_fog_attenuation_not_bevy_fog_color() {
        let lib = library(
            r"
            textures/sfx/beam_dusty2
            {
                cull none
                surfaceparm trans
                {
                    map textures/sfx/beam_1.tga
                    blendFunc add
                }
            }
            textures/sfx/beam_nofog
            {
                nofog
                surfaceparm trans
                {
                    map textures/sfx/beam_1.tga
                    blendFunc add
                }
            }
            ",
        );
        let settings = RenderSettings::with_preset(VisualPreset::EtGold);
        let beam = build_test_material(
            lib.get("textures/sfx/beam_dusty2").expect("beam"),
            false,
            &settings,
        );
        assert_eq!(beam.base.alpha_mode, AlphaMode::Add);
        assert!(
            !beam.base.fog_enabled,
            "Bevy fog must stay off on AlphaMode::Add so black edges do not fog to solid grey"
        );
        assert_ne!(beam.extension.params.flags & Q3_FLAG_ADDITIVE_FOG, 0);
        assert_eq!(beam.extension.params.flags & Q3_FLAG_GLOBAL_FOG, 0);
        assert_eq!(beam.extension.params.flags & Q3_FLAG_LAYER_COVERAGE, 0);

        let nofog = build_test_material(
            lib.get("textures/sfx/beam_nofog").expect("beam_nofog"),
            false,
            &settings,
        );
        assert_eq!(nofog.base.alpha_mode, AlphaMode::Add);
        assert!(!nofog.base.fog_enabled);
        assert_eq!(nofog.extension.params.flags & Q3_FLAG_ADDITIVE_FOG, 0);
        assert_eq!(nofog.extension.params.flags & Q3_FLAG_GLOBAL_FOG, 0);
    }

    #[test]
    fn battery_ocean_additive_base_with_blend_overlay_promotes_to_blended_water() {
        let lib = library(
            r"
            textures/battery/ocean_base
            {
                surfaceparm nonsolid
                surfaceparm trans
            }
            textures/battery/ocean_0
            {
                q3map_baseshader textures/battery/ocean_base
                cull none
                {
                    map textures/liquids_sd/seawall_specular.tga
                    blendFunc GL_ONE GL_ONE
                    rgbGen vertex
                    tcGen environment
                    depthWrite
                }
                {
                    map textures/liquids_sd/sea_bright_na.tga
                    blendFunc blend
                    rgbGen identity
                    alphaGen const 0.8
                    tcmod scroll 0.005 0.03
                }
            }
            textures/battery/ocean_0to1
            {
                q3map_baseshader textures/battery/ocean_base
                cull none
                {
                    map textures/liquids_sd/seawall_specular.tga
                    blendFunc GL_ONE GL_ONE
                    rgbGen vertex
                    tcGen environment
                    depthWrite
                }
                {
                    map textures/liquids_sd/sea_bright_na.tga
                    blendFunc blend
                    rgbGen identity
                    alphaGen const .8
                    tcmod scroll 0.005 0.03
                }
                {
                    map textures/liquids_sd/seawall_foam.tga
                    blendFunc GL_SRC_ALPHA GL_ONE
                    rgbGen wave sin 0.2 0.1 0 0.2
                    alphaGen vertex
                }
            }
            ",
        );
        let enhanced = RenderSettings::with_preset(VisualPreset::EtGold);
        for name in ["textures/battery/ocean_0", "textures/battery/ocean_0to1"] {
            let shader = lib.get(name).unwrap_or_else(|| panic!("{name}"));
            assert!(shader.pbr_hint.is_water, "{name}");
            assert_eq!(map_alpha_mode(shader), AlphaMode::Blend, "{name}");
            assert_eq!(
                lighting_model(shader, false),
                Q3LightingModel::Realtime,
                "{name}"
            );
            let mat = build_test_material(shader, false, &enhanced);
            assert!(
                !mat.base.fog_enabled,
                "{name}: Bevy linear radial fog must stay off on Q3EnhancedMaterial"
            );
            assert_ne!(mat.extension.params.flags & Q3_FLAG_GLOBAL_FOG, 0, "{name}");
            assert_eq!(mat.base.specular_transmission, 1.0, "{name}");
            assert_ne!(mat.extension.params.flags & Q3_FLAG_IS_WATER, 0, "{name}");
            assert_ne!(
                mat.extension.params.flags & Q3_FLAG_LAYER_COVERAGE,
                0,
                "{name}"
            );
            assert_ne!(
                mat.extension.params.flags & Q3_FLAG_VERTEX_TINT,
                0,
                "{name}"
            );
            assert_eq!(
                mat.extension.params.flags & Q3_FLAG_VERTEX_LIGHT,
                0,
                "{name}"
            );
            assert_eq!(
                mat.extension.params.flags & Q3_FLAG_ADDITIVE_FOG,
                0,
                "{name}"
            );
        }
    }

    #[test]
    fn battery_ocean_stays_dark_moody_and_free_of_parallel_foam_or_wave_bands() {
        let battery_fog = super::super::fog::FogSpec::from_fog_parms(&etgold_shader::FogParms {
            color: Vec3::splat(0.4),
            depth_for_opaque: 8192.0,
        })
        .unwrap();
        let battery_fog_lin = super::super::fog::srgb_decode_vec3(Vec3::splat(0.4)).extend(1.0);
        // Authored `sea_bright_na.tga` dark Atlantic slate-blue (`sRGB ~45, 62, 74`, alpha 0.8).
        let sea_lin = super::super::fog::srgb_decode_vec3(Vec3::new(45.0, 62.0, 74.0) / 255.0);

        let battery_mid_ocean = evaluate_water_shading_breakdown(&WaterShadingInputs {
            world_xz: Vec2::new(640.0, -920.0),
            time_sec: 4.5,
            water_quality: 1.0,
            cam_dist: 1100.0,
            // Grazing Atlantic view (~12 deg elevation).
            view_dir: Vec3::new(0.0, 0.21, 0.98).normalize(),
            authored_albedo: sea_lin.extend(0.8),
            water_tint: Q3EnhancedUniform::default().water_tint,
            is_layered_ocean: true,
            refracted_bg: Vec3::new(0.06, 0.05, 0.04),
            optical_depth: 180.0,
            vertical_depth: 140.0,
            water_fog: Vec4::ZERO,
            ambient_lin: Vec3::splat(0.90),
            sun_color_lin: Vec3::new(0.55, 0.58, 0.62),
            sun_dir: Vec3::new(0.3, 0.7, 0.6).normalize(),
            map_fog_linear: Some(battery_fog_lin),
            ibl_sky_tint: None,
            depth_absorption_scale: 0.014,
        });

        let fogged_lin = super::super::fog::blend_global_fog_display_space(
            battery_mid_ocean.final_linear,
            &battery_fog,
            1100.0,
        );
        let fogged_srgb = super::super::fog::srgb_encode_vec3(fogged_lin) * 255.0;
        // Battery must read as dark, cool grey-blue Atlantic water (not milky cream-white ~136).
        assert!(
            fogged_srgb.x < 115.0 && fogged_srgb.y < 120.0 && fogged_srgb.z < 126.0,
            "Battery ocean too bright: sRGB={fogged_srgb:?}"
        );
        assert!(
            fogged_srgb.z >= fogged_srgb.x,
            "Battery ocean must keep cool blue-grey hue: sRGB={fogged_srgb:?}"
        );
        assert!(
            battery_mid_ocean.fresnel <= 0.62,
            "grazing Fresnel must stay bounded on choppy water: {}",
            battery_mid_ocean.fresnel
        );
        assert_eq!(
            battery_mid_ocean.foam_amount, 0.0,
            "deep ocean must have zero shoreline foam"
        );

        // Gently sloping Battery beach (`depth = 9..36` units) must have zero foam bands (strictly
        // restricted to tight ~0..8u rock/beach contact).
        for depth in [9.0_f32, 12.0, 18.0, 24.0, 32.0] {
            let beach = evaluate_water_shading_breakdown(&WaterShadingInputs {
                world_xz: Vec2::new(120.0, -depth * 8.0),
                time_sec: 3.0,
                water_quality: 1.0,
                cam_dist: 300.0,
                view_dir: Vec3::new(0.0, 0.45, 0.89).normalize(),
                authored_albedo: sea_lin.extend(0.8),
                water_tint: Q3EnhancedUniform::default().water_tint,
                is_layered_ocean: true,
                refracted_bg: Vec3::new(0.14, 0.12, 0.10),
                optical_depth: depth,
                vertical_depth: depth,
                water_fog: Vec4::ZERO,
                ambient_lin: Vec3::splat(0.90),
                sun_color_lin: Vec3::new(0.55, 0.58, 0.62),
                sun_dir: Vec3::new(0.3, 0.7, 0.6).normalize(),
                map_fog_linear: Some(battery_fog_lin),
                ibl_sky_tint: None,
                depth_absorption_scale: 0.014,
            });
            assert_eq!(
                beach.foam_amount, 0.0,
                "depth {depth}u outside 0..8u rock/beach contact must stay foam-free"
            );
        }

        // Tight contact edge (`depth = 1.5u`) produces broken noise-modulated foam capped <= 0.58.
        let mut contact_foams = Vec::new();
        for i in 0..16 {
            let sample = evaluate_water_shading_breakdown(&WaterShadingInputs {
                world_xz: Vec2::new(i as f32 * 29.0, -40.0),
                time_sec: 2.0,
                water_quality: 1.0,
                cam_dist: 240.0,
                view_dir: Vec3::new(0.0, 0.55, 0.84).normalize(),
                authored_albedo: sea_lin.extend(0.8),
                water_tint: Q3EnhancedUniform::default().water_tint,
                is_layered_ocean: true,
                refracted_bg: Vec3::new(0.14, 0.12, 0.10),
                optical_depth: 1.5,
                vertical_depth: 1.5,
                water_fog: Vec4::ZERO,
                ambient_lin: Vec3::splat(0.90),
                sun_color_lin: Vec3::new(0.55, 0.58, 0.62),
                sun_dir: Vec3::new(0.3, 0.7, 0.6).normalize(),
                map_fog_linear: Some(battery_fog_lin),
                ibl_sky_tint: None,
                depth_absorption_scale: 0.014,
            });
            assert!(sample.foam_amount <= 0.58);
            assert!(sample.foam_color.max_element() <= 0.45);
            contact_foams.push(sample.foam_amount);
        }
        let max_f = contact_foams.iter().copied().fold(0.0_f32, f32::max);
        let min_f = contact_foams.iter().copied().fold(1.0_f32, f32::min);
        assert!(
            max_f > 0.08 && (max_f - min_f) > 0.05,
            "tight contact foam should be visibly broken up by noise (min={min_f}, max={max_f})"
        );
    }

    #[test]
    fn water_waves_stay_isotropic_and_organic_at_mid_range_and_keep_oasis_and_fueldump_clean() {
        // Sample slopes across a mid-range ocean grid (`cam_dist = 1000u`) and confirm energy is
        // spread across both orthogonal axes rather than collapsing into 1D parallel stripes.
        let mut sx_sq = 0.0_f32;
        let mut sz_sq = 0.0_f32;
        for ix in 0..16 {
            for iz in 0..16 {
                let p = Vec2::new(ix as f32 * 43.0, iz as f32 * 43.0);
                let s = sample_water_waves_cpu(p, 7.25, 1.0, 1000.0, Vec2::ZERO, false);
                assert!(s.slope.is_finite() && s.height.is_finite() && s.crest.is_finite());
                sx_sq += s.slope.x * s.slope.x;
                sz_sq += s.slope.y * s.slope.y;
            }
        }
        let ratio = sx_sq.min(sz_sq) / sx_sq.max(sz_sq).max(1e-6);
        assert!(
            ratio > 0.45 && sx_sq > 0.5,
            "mid-range waves need 2D chop (sx_sq={sx_sq}, sz_sq={sz_sq}, ratio={ratio})"
        );

        // Oasis (`siwa_water`) shallow pool: crisp seabed refraction preserved, no foam blowout.
        let oasis = evaluate_water_shading_breakdown(&WaterShadingInputs {
            world_xz: Vec2::new(200.0, 320.0),
            time_sec: 1.5,
            water_quality: 1.0,
            cam_dist: 220.0,
            view_dir: Vec3::new(0.0, 0.72, 0.69).normalize(),
            authored_albedo: Vec4::new(0.08, 0.22, 0.26, 0.52),
            water_tint: Q3EnhancedUniform::default().water_tint,
            is_layered_ocean: false,
            refracted_bg: Vec3::new(0.38, 0.30, 0.20),
            optical_depth: 22.0,
            vertical_depth: 18.0,
            water_fog: Vec4::new(0.08, 0.24, 0.28, 0.5),
            ambient_lin: Vec3::splat(0.90),
            sun_color_lin: Vec3::new(1.8, 1.6, 1.3),
            sun_dir: Vec3::new(0.4, 0.85, 0.35).normalize(),
            map_fog_linear: Some(
                super::super::fog::srgb_decode_vec3(Vec3::new(0.77, 0.64, 0.46)).extend(1.0),
            ),
            ibl_sky_tint: Some(Vec3::new(0.32, 0.44, 0.62)),
            depth_absorption_scale: 0.014,
        });
        assert!(
            oasis.depth_transmittance.y > 0.65 && oasis.depth_transmittance.z > 0.75,
            "Oasis shallow pool must stay optically transparent: {:?}",
            oasis.depth_transmittance
        );
        assert_eq!(oasis.foam_amount, 0.0);
        assert!(oasis.final_srgb.is_finite() && oasis.body.max_element() > 0.10);

        // Fuel Dump cold river: clean refraction & overcast reflection with no distance fog.
        let fueldump = evaluate_water_shading_breakdown(&WaterShadingInputs {
            world_xz: Vec2::new(-310.0, 140.0),
            time_sec: 2.0,
            water_quality: 1.0,
            cam_dist: 350.0,
            view_dir: Vec3::new(0.0, 0.50, 0.87).normalize(),
            authored_albedo: Vec4::new(0.05, 0.09, 0.12, 0.58),
            water_tint: Q3EnhancedUniform::default().water_tint,
            is_layered_ocean: false,
            refracted_bg: Vec3::new(0.14, 0.16, 0.18),
            optical_depth: 36.0,
            vertical_depth: 28.0,
            water_fog: Vec4::ZERO,
            ambient_lin: Vec3::splat(0.90),
            sun_color_lin: Vec3::new(0.75, 0.82, 0.92),
            sun_dir: Vec3::new(0.3, 0.75, 0.58).normalize(),
            map_fog_linear: None,
            ibl_sky_tint: None,
            depth_absorption_scale: 0.014,
        });
        assert!(fueldump.final_srgb.is_finite());
        assert!(fueldump.body.z >= fueldump.body.x);
        assert_eq!(fueldump.foam_amount, 0.0);

        // Water diagnostic mode (`fog_info.w`) is preserved across `Q3SharedUniforms::apply`
        // and wired in `q3_enhanced.wgsl`.
        let shared = Q3SharedUniforms {
            underwater_medium: 1,
            ..Default::default()
        };
        let mut params = Q3EnhancedUniform::default();
        params.fog_info.w = Q3_WATER_DEBUG_FOAM;
        shared.apply(&mut params);
        assert_eq!(params.fog_info.z, 1);
        assert_eq!(params.fog_info.w, Q3_WATER_DEBUG_FOAM);
        assert!(!shared.needs_update(&params));
        assert!(Q3_ENHANCED_SHADER_SOURCE.contains("let water_debug = (*q3).fog_info.w;"));
        assert!(Q3_ENHANCED_SHADER_SOURCE.contains("fn q3_global_fog_alpha("));
        assert!(!Q3_ENHANCED_SHADER_SOURCE.contains("sin(shore_depth * 0.55"));
    }

    #[test]
    fn authored_metallic_map_gates_nonzero_scalar_on_dielectric_hint_and_binds_occlusion() {
        let lib = library(
            r#"
            textures/wood/crate_with_rivets
            {
                surfaceparm woodsteps
                {
                    map textures/wood/crate_with_rivets.tga
                }
                {
                    map $lightmap
                    blendFunc filter
                }
            }
            "#,
        );
        let wood = lib
            .get("textures/wood/crate_with_rivets")
            .expect("wood shader");
        assert!(
            wood.pbr_hint.metallic <= 0.01,
            "wood shader must be classified as dielectric"
        );

        let enhanced = RenderSettings::with_preset(VisualPreset::EtGold);
        let classic = RenderSettings::with_preset(VisualPreset::Classic);

        // Without an authored metallic map, dielectric hint keeps metallic at 0.0.
        let (r_no_m, m_no_m) = standard_pbr_scalars(wood, true, &enhanced, true, false);
        assert_eq!(r_no_m, 1.0);
        assert_eq!(m_no_m, 0.0);

        // With an authored `_m`/`_orm` map, dielectric hint must NOT zero out metallic scalar (#14)
        // and EtGold preserves full `1.0` scalar without 0.3x attenuation (#10).
        let (r_with_m, m_with_m) = standard_pbr_scalars(wood, true, &enhanced, true, true);
        assert_eq!(r_with_m, 1.0);
        assert!(
            (m_with_m - 1.0).abs() < 1e-6,
            "expected full authored metallic scalar 1.0 in EtGold, got {m_with_m}"
        );

        // Classic always forces metallic = 0.0 and omits occlusion_texture.
        let (_, m_classic) = standard_pbr_scalars(wood, true, &classic, true, true);
        assert_eq!(m_classic, 0.0);

        let mut images = Assets::<Image>::default();
        let diff_h = images.add(Image::default());
        let mr_h = images.add(Image::default());
        let ao_h = images.add(Image::default());

        let mat = build_q3_enhanced_material_with_pbr(
            Q3MaterialBuildInputs {
                shader: wood,
                diffuse_texture: diff_h.clone(),
                normal_texture: None,
                roughness_texture: Some(mr_h.clone()),
                height_texture: None,
                diffuse_dims: Some((256, 256)),
                has_lightmap: true,
                settings: &enhanced,
                layer_textures: Default::default(),
            },
            Q3PbrSidecarInputs {
                occlusion_texture: Some(ao_h.clone()),
                has_authored_metallic_map: true,
            },
        );
        assert!((mat.base.metallic - 1.0).abs() < 1e-6);
        assert_eq!(mat.base.occlusion_texture.as_ref(), Some(&ao_h));
        assert_ne!(
            mat.extension.params.exp_info.z & Q3_META_BAKED_METAL,
            0,
            "authored metallic map on baked dielectric must enable Visual Lab IBL metal boost"
        );

        let classic_mat = build_q3_enhanced_material_with_pbr(
            Q3MaterialBuildInputs {
                shader: wood,
                diffuse_texture: diff_h,
                normal_texture: None,
                roughness_texture: Some(mr_h),
                height_texture: None,
                diffuse_dims: Some((256, 256)),
                has_lightmap: true,
                settings: &classic,
                layer_textures: Default::default(),
            },
            Q3PbrSidecarInputs {
                occlusion_texture: Some(ao_h),
                has_authored_metallic_map: true,
            },
        );
        assert_eq!(classic_mat.base.metallic, 0.0);
        assert!(classic_mat.base.occlusion_texture.is_none());
        assert!(classic_mat.base.metallic_roughness_texture.is_none());
    }

    #[test]
    fn emissive_lamp_strength_is_calibrated_for_soft_bloom_and_black_in_classic() {
        let lib = library(
            r#"
            textures/lights/dim_sconce
            {
                q3map_surfacelight 100
                { map textures/lights/dim_sconce.tga }
            }
            textures/lights/hot_lantern
            {
                q3map_surfacelight 2000
                { map textures/lights/hot_lantern.tga }
            }
            textures/lights/named_glow_lamp
            {
                {
                    map textures/lights/named_glow_lamp.tga
                    blendFunc add
                }
            }
            "#,
        );
        let enhanced = RenderSettings::with_preset(VisualPreset::EtGold);
        let classic = RenderSettings::with_preset(VisualPreset::Classic);

        let dim = build_test_material(
            lib.get("textures/lights/dim_sconce").expect("dim"),
            true,
            &enhanced,
        );
        assert!((dim.base.emissive.red - 0.45).abs() < 1e-5);

        let hot = build_test_material(
            lib.get("textures/lights/hot_lantern").expect("hot"),
            true,
            &enhanced,
        );
        assert!((hot.base.emissive.red - 2.2).abs() < 1e-5);

        let named = build_test_material(
            lib.get("textures/lights/named_glow_lamp").expect("named"),
            false,
            &enhanced,
        );
        assert!((named.base.emissive.red - 1.15).abs() < 1e-5);

        let hot_classic = build_test_material(
            lib.get("textures/lights/hot_lantern").expect("hot classic"),
            true,
            &classic,
        );
        assert_eq!(hot_classic.base.emissive, LinearRgba::BLACK);
        assert!(hot_classic.base.emissive_texture.is_none());
    }

    #[test]
    fn deluxemap_binding_gates_eligibility_preserves_pipeline_key_and_respects_classic() {
        let lib = library(
            r#"
            textures/test/wall
            {
                { map textures/test/wall.tga }
                { map $lightmap
                  blendFunc filter }
            }
            textures/test/pool
            {
                surfaceparm water
                surfaceparm trans
                { map textures/test/water.tga
                  blendFunc blend }
            }
            textures/test/glass
            {
                surfaceparm glass
                surfaceparm trans
                { map textures/test/glass.tga
                  blendFunc blend }
            }
            "#,
        );
        let enhanced = RenderSettings::with_preset(VisualPreset::EtGold);
        let classic = RenderSettings::with_preset(VisualPreset::Classic);
        let mut images = Assets::<Image>::default();
        let deluxe_handle = images.add(Image::default());

        // Lightmapped opaque wall receives the deluxemap binding & active flag without splitting
        // pipeline specialization keys.
        let wall_def = lib.get("textures/test/wall").expect("wall");
        let mut wall = build_test_material(wall_def, true, &enhanced);
        assert!(wall.extension.deluxemap_texture.is_none());
        assert_eq!(wall.extension.params.exp_info.w & Q3_DELUXE_ACTIVE, 0);

        attach_deluxemap(&mut wall, Some(deluxe_handle.clone()));
        assert_eq!(
            wall.extension.deluxemap_texture.as_ref(),
            Some(&deluxe_handle)
        );
        assert_ne!(wall.extension.params.exp_info.w & Q3_DELUXE_ACTIVE, 0);
        assert_eq!(wall.extension.params.flags & Q3_FLAG_ET_GAMMA_LIGHT, 0);
        assert_eq!(
            Q3EnhancedKey::from(&wall.extension),
            Q3EnhancedKey::default()
        );

        // Clearing detaches texture and clears Q3_DELUXE_ACTIVE cleanly.
        attach_deluxemap(&mut wall, None);
        assert!(wall.extension.deluxemap_texture.is_none());
        assert_eq!(wall.extension.params.exp_info.w & Q3_DELUXE_ACTIVE, 0);

        // Vertex-lit (non-lightmapped), water, and glass surfaces reject deluxemap activation.
        let mut vertex_lit = build_test_material(wall_def, false, &enhanced);
        attach_deluxemap(&mut vertex_lit, Some(deluxe_handle.clone()));
        assert!(vertex_lit.extension.deluxemap_texture.is_none());
        assert_eq!(vertex_lit.extension.params.exp_info.w & Q3_DELUXE_ACTIVE, 0);

        let mut water = build_test_material(
            lib.get("textures/test/pool").expect("pool"),
            true,
            &enhanced,
        );
        attach_deluxemap(&mut water, Some(deluxe_handle.clone()));
        assert!(water.extension.deluxemap_texture.is_none());
        assert_eq!(water.extension.params.exp_info.w & Q3_DELUXE_ACTIVE, 0);

        let mut glass = build_test_material(
            lib.get("textures/test/glass").expect("glass"),
            true,
            &enhanced,
        );
        attach_deluxemap(&mut glass, Some(deluxe_handle.clone()));
        assert!(glass.extension.deluxemap_texture.is_none());
        assert_eq!(glass.extension.params.exp_info.w & Q3_DELUXE_ACTIVE, 0);

        // Classic preset keeps Q3_FLAG_ET_GAMMA_LIGHT set (so `q3_enhanced.wgsl` bypasses all
        // deluxemap shading while still allowing seamless live Classic <-> EtGold toggling).
        let mut classic_wall = build_test_material(wall_def, true, &classic);
        attach_deluxemap(&mut classic_wall, Some(deluxe_handle));
        assert_ne!(
            classic_wall.extension.params.flags & Q3_FLAG_ET_GAMMA_LIGHT,
            0
        );
        assert_eq!(
            with_et_gamma_light(classic_wall.extension.params.flags, VisualPreset::EtGold)
                & Q3_FLAG_ET_GAMMA_LIGHT,
            0
        );
        // Shader source binds deluxemap at slot 108 for both bindless and non-bindless paths.
        assert!(Q3_ENHANCED_SHADER_SOURCE.contains("deluxemap_texture: u32"));
        assert!(Q3_ENHANCED_SHADER_SOURCE.contains("@binding(108)"));
        assert!(Q3_ENHANCED_SHADER_SOURCE.contains("q3_deluxemap_texture"));
        assert!(Q3_ENHANCED_SHADER_SOURCE.contains("Q3_DELUXE_ACTIVE"));
    }

    #[test]
    fn full_metallic_in_etgold_keeps_painted_armor_dielectric_and_classic_at_zero() {
        let lib = library(
            r#"
            textures/metal/bunker_grate
            {
                surfaceparm metalsteps
                { map textures/metal/bunker_grate.tga }
                { map $lightmap
                  blendFunc filter }
            }
            models/mapobjects/tanks_sd/churchill_hull
            {
                { map models/mapobjects/tanks_sd/churchill_hull.tga
                  rgbGen lightingDiffuse }
            }
            "#,
        );
        let enhanced = RenderSettings::with_preset(VisualPreset::EtGold);
        let classic = RenderSettings::with_preset(VisualPreset::Classic);

        let grate = lib.get("textures/metal/bunker_grate").expect("grate");
        assert!(grate.pbr_hint.metallic >= 0.75);
        let (_, m_untex) = standard_pbr_scalars(grate, true, &enhanced, false, false);
        assert!(
            (m_untex - grate.pbr_hint.metallic).abs() < 1e-6,
            "EtGold must restore full bare-metal hint without 0.3x nerf, got {m_untex}"
        );
        let (_, m_tex) = standard_pbr_scalars(grate, true, &enhanced, true, false);
        assert!((m_tex - 1.0).abs() < 1e-6);
        let (_, m_classic) = standard_pbr_scalars(grate, true, &classic, false, false);
        assert_eq!(m_classic, 0.0, "Classic must remain strictly non-metallic");

        // Painted military armor (Gold Rush tank/truck) stays dielectric (metallic = 0.0).
        let tank = lib
            .get("models/mapobjects/tanks_sd/churchill_hull")
            .expect("tank");
        assert_eq!(tank.pbr_hint.metallic, 0.0);
        let (_, m_tank) = standard_pbr_scalars(tank, false, &enhanced, false, false);
        assert_eq!(m_tank, 0.0);
        let (_, m_tank_tex) = standard_pbr_scalars(tank, false, &enhanced, true, false);
        assert_eq!(m_tank_tex, 0.0);
    }

    #[test]
    fn directional_lightgrid_variant_encodes_hull_gradient_and_dedups_uniform_zones() {
        let amb = Vec3::new(0.25, 0.25, 0.25);
        let dir_col = Vec3::new(0.6, 0.55, 0.5);
        let dir = Vec3::new(0.0, 1.0, 0.0);

        // Zero gradient normalizes hull_radius to 0 so uniform zones share the exact same key.
        let k_plain = LightgridVariantKey::directional(amb, dir_col, dir);
        let k_zero_grad =
            LightgridVariantKey::directional_with_gradient(amb, dir_col, dir, Vec3::ZERO, 128.0);
        assert_eq!(k_plain, k_zero_grad);

        // Non-zero gradient round-trips into `exp_lg_grad` with hull clamp radius.
        let grad = Vec3::new(0.006, 0.003, -0.0045);
        let k_grad = LightgridVariantKey::directional_with_gradient(amb, dir_col, dir, grad, 128.0);
        assert_ne!(k_grad, k_plain);
        let (decoded_g, decoded_r) = k_grad.directional_gradient().expect("gradient");
        assert!((decoded_r - 128.0).abs() < 1e-4);
        assert!((decoded_g - grad).abs().max_element() < 0.002);

        let mut mat = Q3EnhancedMaterial::default();
        k_grad.apply_q3(&mut mat, Color::WHITE);
        assert_ne!(mat.extension.params.exp_info.x & Q3_EXP_DIR_LIGHTGRID, 0);
        assert_eq!(mat.extension.params.exp_lg_grad.w, 128.0);
        assert!((mat.extension.params.exp_lg_grad.truncate() - decoded_g).length() < 1e-6);

        // Shader mirror declares both Issue #10 and Issue #12 uniform fields.
        assert!(Q3_ENHANCED_SHADER_SOURCE.contains("exp_interior_probe: vec4<f32>"));
        assert!(Q3_ENHANCED_SHADER_SOURCE.contains("exp_lg_grad: vec4<f32>"));
    }
}
