//! `Q3EnhancedMaterial` GPU layout: `Q3_*` uniform flag constants mirrored by
//! `q3_enhanced.wgsl`, the uniform structs, and the `MaterialExtension` pipeline specialization.

use bevy::asset::uuid_handle;
use bevy::mesh::MeshVertexBufferLayoutRef;
use bevy::pbr::{
    ExtendedMaterial, MaterialExtension, MaterialExtensionKey, MaterialExtensionPipeline,
    MeshPipelineKey,
};
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, ColorWrites, CompareFunction, FragmentState, RenderPipelineDescriptor, ShaderType,
    SpecializedMeshPipelineError,
};
use bevy::shader::{ShaderDefVal, ShaderRef};

use crate::render::fog::FogVolume;
use crate::render::visual_lab::{
    Q3_FOLIAGE_SWAY_SHADER_HANDLE, Q3_WATER_WAVES_SHADER_HANDLE, foliage_sway_vertex_attribute,
    water_waves_vertex_attribute,
};

/// Stable UUID handle for the embedded `q3_enhanced.wgsl` WESL/WGSL material extension shader.
pub const Q3_ENHANCED_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001101");

/// Embedded shader source loaded as WESL so Bevy 0.20 resolves `bevy_pbr::*` imports regardless
/// of working directory.
pub const Q3_ENHANCED_SHADER_SOURCE: &str =
    include_str!("../../../assets/shaders/q3_enhanced.wgsl");

/// Stable UUID handle for the dedicated minimal `q3_prepass.wgsl` prepass fragment shader.
pub const Q3_PREPASS_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001105");

/// Embedded body of the dedicated prepass fragment shader (splices material structs from
/// [`Q3_ENHANCED_SHADER_SOURCE`] via `foliage_sway_shader_source_with_body`).
pub(crate) const Q3_PREPASS_SHADER_BODY: &str =
    include_str!("../../../assets/shaders/q3_prepass.wgsl");

/// Stable UUID handle for the shared `64×1` `Rgba16Float` scene-global uniform texture (#96).
///
/// Holds view-global state (`night`, `r_overBrightBits`, `underwater_medium`, `water_surface_y` /
/// `valid`, global wetness scalar, and localized BSP `fog_volumes`) updated in-place via
/// `render_queue.write_texture` so water transitions, night fades, overbright changes, and fog
/// volume updates never mutate per-material [`Q3EnhancedMaterial`] assets or rebuild bind groups.
pub const Q3_GLOBAL_SCENE_TEXTURE_HANDLE: Handle<Image> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-000000001106");

/// Width (in `Rgba16Float` texels) of the shared scene-global texture (`64 × 8 = 512` bytes,
/// power-of-two and 256-byte row aligned).
pub const Q3_GLOBAL_SCENE_TEX_WIDTH: u32 = 64;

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
/// Uniform flag: first-stage blend ignores source alpha (`blendFunc filter` / inverse filter /
/// `GL_ONE GL_ONE` additive); texture alpha is forced to `1` so Bevy's premultiplication preserves
/// exact OpenGL source factors.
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
/// (#279). Volumes live in the shared scene texture ([`Q3_GLOBAL_SCENE_TEXTURE_HANDLE`], #96).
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
/// Eligibility metadata: architectural stone/brick/concrete/wood surface that receives
/// calibrated subtle close-range tiled micro-detail (preserving authored mortar and plank seams).
pub const Q3_META_SUBTLE_MICRO_DETAIL: u32 = 1 << 6;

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
/// Every entity-colour stage extension flag (mirrored by `q3_enhanced.wgsl`).
#[cfg(test)]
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
    /// GPU form of a [`FogVolume`].
    #[must_use]
    pub fn from_volume(volume: &FogVolume) -> Self {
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
    /// Non-zero when the active map has localized BSP fog volumes (`LUMP_FOGS`) and this material
    /// receives `RB_FogPass` ([`Q3_FLAG_FOG_PASS`]). Drives [`Q3EnhancedKey::FOG_VOLUMES`] without
    /// duplicating volume data per material (#96).
    pub fog_volumes_active: u32,
    /// Water diagnostic view mode (`0` = off, `1` = body, `2` = reflection, `3` = depth,
    /// `4` = foam; read by `q3_enhanced.wgsl`).
    pub water_debug: u32,
    /// Alignment padding completing the 16-byte scalar row with `flags`.
    pub _pad0: u32,
    /// CPU-evaluated base stage `rgbGen` (`rgb`) / `alphaGen` (`a`) multiplier.
    pub base_color_mod: Vec4,
    /// `x`: "ET unit light" scale (preset lightmap exposure) for baked vertex lighting and
    /// additive post-light layers, `y`: active layer count, `z`: reserved (`r_overBrightBits`
    /// lives in the shared scene texture, #96), `w`: stage clock offset in seconds (`remapShader`
    /// `timeOffset`, #286).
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
    /// Visual Lab (M7): `xyz` = directional lightgrid incoming direction (Bevy space), `w` = `1.0`
    /// when per-instance lightgrid samples are loaded from the shared `64×64` `Rgba16Float` table
    /// bound at `deluxemap_texture` (`@binding(108)`) indexed by `MeshTag` (#97).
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
}

impl Default for Q3EnhancedUniform {
    fn default() -> Self {
        Self {
            tc_mod_a: Vec4::ZERO,
            tc_mod_b: Vec4::new(0.0, 0.0, 1.0, 1.0),
            water_tint: Vec4::new(0.42, 0.66, 0.78, 0.90),
            runtime: Vec4::new(-1.0, 1.1, 0.55, 1.0),
            flags: 0,
            fog_volumes_active: 0,
            water_debug: 0,
            _pad0: 0,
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

/// Compact pipeline specialization key of [`Q3EnhancedExtension`] (#203, #117).
///
/// Carries true pipeline-state differences (`depthWrite` / `depthFunc`, `nodraw`, `polygonOffset`)
/// plus five high-impact shader-def gates (`Q3_DISTANCE_CULL`, `Q3_WATER`, `Q3_MULTI_LAYER`,
/// `Q3_POM`, `Q3_FOG_VOLUMES`) that strip large cold paths (~850 lines of water SSR/waves/foam,
/// 3-layer compositing live across PBR lighting, POM raymarching, and 8-volume brush fog) from
/// plain opaque single-stage walls, characters, and viewmodels to cut VGPR pressure and improve
/// GPU wavefront occupancy.
///
/// All other Q3 / Visual Lab features stay under uniform control flow (`var<uniform> q3`) in
/// `q3_enhanced.wgsl` so map opening keeps a compact pipeline set.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Q3EnhancedKey {
    /// `Q3EnhancedKey::*` bits.
    pub bits: u32,
}

impl Q3EnhancedKey {
    /// `distanceCull` foliage fade on a non-`Mask` surface: the only Q3-specific `discard`
    /// (`Q3_DISTANCE_CULL`). `AlphaMode::Mask` surfaces already have `MAY_DISCARD` and reuse it.
    pub const DISTANCE_CULL: u32 = 1 << 0;
    /// Reflective animated water ([`Q3_FLAG_IS_WATER`]): enables wave, shore, foam, refraction,
    /// and SSR paths (`Q3_WATER`).
    pub const WATER: u32 = 1 << 1;
    /// Multi-stage compositing (`light_params.y > 0.5`): enables extra stage sampling,
    /// gamma-space compositing, and post-light blends (`Q3_MULTI_LAYER`).
    pub const MULTI_LAYER: u32 = 1 << 2;
    /// Parallax Occlusion Mapping ([`Q3_EXP_POM`]): enables height-map raymarch UV offset
    /// (`Q3_POM`).
    pub const POM: u32 = 1 << 3;
    /// Localized BSP brush fog volumes ([`Q3_FLAG_FOG_PASS`] with `fog_volumes_active != 0`):
    /// enables `q3_brush_fog` volume projection (`Q3_FOG_VOLUMES`).
    pub const FOG_VOLUMES: u32 = 1 << 4;
    /// Classic SDR baked-light fast path ([`Q3_FLAG_ET_GAMMA_LIGHT`] with no Visual Lab, water,
    /// or glass): strips Bevy PBR lighting, Visual Lab, night dew, deluxemap, hybrid sun, and
    /// aerial perspective from `q3_enhanced.wgsl` at compile time (`Q3_CLASSIC`).
    pub const CLASSIC: u32 = 1 << 5;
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
    pub const SHADER_DEFS: [(u32, &'static str); 6] = [
        (Self::DISTANCE_CULL, "Q3_DISTANCE_CULL"),
        (Self::WATER, "Q3_WATER"),
        (Self::MULTI_LAYER, "Q3_MULTI_LAYER"),
        (Self::POM, "Q3_POM"),
        (Self::FOG_VOLUMES, "Q3_FOG_VOLUMES"),
        (Self::CLASSIC, "Q3_CLASSIC"),
    ];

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
        if (p.flags & Q3_FLAG_IS_WATER) != 0 {
            bits |= Self::WATER;
        }
        if p.light_params.y > 0.5 {
            bits |= Self::MULTI_LAYER;
        }
        if (p.exp_info.x & Q3_EXP_POM) != 0 {
            bits |= Self::POM;
        }
        if (p.flags & Q3_FLAG_FOG_PASS) != 0 && p.fog_volumes_active != 0 {
            bits |= Self::FOG_VOLUMES;
        }
        if ((p.flags & Q3_FLAG_ET_GAMMA_LIGHT) != 0
            || ((p.flags & Q3_FLAG_FULLBRIGHT) != 0 && p.runtime.z <= 0.05))
            && p.exp_info.x == 0
            && (p.flags & (Q3_FLAG_IS_WATER | Q3_FLAG_IS_GLASS)) == 0
        {
            bits |= Self::CLASSIC;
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
/// DX12, and Metal, while falling back transparently to per-material `@binding(100..=111)` bind
/// groups on non-bindless GPUs.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone)]
#[bind_group_data(Q3EnhancedKey)]
#[data(100, Q3EnhancedUniform, binding_array(101))]
#[bindless(index_table(range(100..112), binding(100)))]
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
    /// Baked directional deluxemap atlas page (`Rgba8Unorm`, linear, Issue #9) on lightmapped
    /// surfaces (`Q3_DELUXE_ACTIVE`), or the shared `64×64` `Rgba16Float` per-instance lightgrid
    /// table (`ModelMaterialCache::LIGHTGRID_TABLE_TEXTURE_HANDLE`) on instanced dynamic models
    /// (`exp_lg_dir.w > 0.5`, #97). Shares `pbr_bindings::base_color_sampler` (or `textureLoad`
    /// for lightgrid slots) to stay within Metal/WebGPU's 16-sampler limit (`#343`).
    #[texture(108)]
    pub deluxemap_texture: Option<Handle<Image>>,
    /// Visual Lab (`#193` / `#202`): height map for optional Parallax Occlusion Mapping.
    /// Shares `pbr_bindings::base_color_sampler` (repeating linear) to save a sampler slot
    /// (`#343`).
    #[texture(109)]
    pub height_texture: Option<Handle<Image>>,
    /// Shared `64×1` `Rgba16Float` scene-global uniform texture (#96) holding view-global state
    /// (`night`, `r_overBrightBits`, `underwater_medium`, `water_surface_y/valid`, wetness scalar,
    /// and localized BSP `fog_volumes`). Read via `textureLoad` at mip 0 (no sampler slot,
    /// in-place `write_texture` updates without mutating per-material assets).
    #[texture(110)]
    pub global_scene_texture: Option<Handle<Image>>,
    /// Shared `1024×512` `Rgba8Unorm` linear close-up detail-map atlas (8 material tiles with
    /// zero-mean tangent normals, achromatic micro-albedo, and micro-roughness). Shares
    /// `pbr_bindings::base_color_sampler` via `textureSampleGrad` (zero extra sampler slots).
    #[texture(111)]
    pub detail_atlas_texture: Option<Handle<Image>>,
}

impl Default for Q3EnhancedExtension {
    fn default() -> Self {
        Self {
            params: Q3EnhancedUniform::default(),
            layer0_texture: None,
            layer1_texture: None,
            layer2_texture: None,
            ceiling_texture: None,
            deluxemap_texture: None,
            height_texture: None,
            global_scene_texture: Some(Q3_GLOBAL_SCENE_TEXTURE_HANDLE),
            detail_atlas_texture: Some(super::detail_atlas::Q3_DETAIL_ATLAS_TEXTURE_HANDLE),
        }
    }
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

    /// Depth / normal prepass and shadow passes run the dedicated minimal `q3_prepass.wgsl`
    /// shader so alpha-tested surfaces cut out with the main pass's base `tcMod`, `alphaGen`,
    /// and `alphaFunc LT128` without compiling the full 4k-line `q3_enhanced.wgsl` (#278).
    fn prepass_fragment_shader() -> ShaderRef {
        Q3_PREPASS_SHADER_HANDLE.into()
    }

    fn specialize(
        _pipeline: &MaterialExtensionPipeline,
        descriptor: &mut RenderPipelineDescriptor,
        layout: &MeshVertexBufferLayoutRef,
        key: MaterialExtensionKey<Self>,
    ) -> Result<(), SpecializedMeshPipelineError> {
        let mesh_key = key.mesh_key;
        let key = key.bind_group_data;
        // Foliage / banner batches with a sway weight attribute (#195) or GPU water-wave meshes
        // with a shoreline damping attribute (#95) swap Bevy's mesh vertex stage (forward, prepass
        // and shadow passes) for the corresponding vertex shader.
        if let Some(sway_weight) = foliage_sway_vertex_attribute(layout)
            && let Some(buffer) = descriptor.vertex.buffers.first_mut()
        {
            buffer.attributes.push(sway_weight);
            descriptor.vertex.shader = Q3_FOLIAGE_SWAY_SHADER_HANDLE;
        } else if let Some(wave_damping) = water_waves_vertex_attribute(layout)
            && let Some(buffer) = descriptor.vertex.buffers.first_mut()
        {
            buffer.attributes.push(wave_damping);
            descriptor.vertex.shader = Q3_WATER_WAVES_SHADER_HANDLE;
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
                shader: Q3_PREPASS_SHADER_HANDLE,
                shader_defs: descriptor.vertex.shader_defs.clone(),
                targets: Vec::new(),
                ..default()
            });
        }
        let mut main_pass = !is_prepass;
        if let Some(fragment) = descriptor.fragment.as_mut()
            && (fragment.shader == Q3_ENHANCED_SHADER_HANDLE
                || fragment.shader == Q3_PREPASS_SHADER_HANDLE)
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
            let may_discard = has_def(&fragment.shader_defs, "MAY_DISCARD");
            if !is_shadow_pass && !may_discard && key.contains(Q3EnhancedKey::DISTANCE_CULL) {
                fragment.shader_defs.push("Q3_DISTANCE_CULL".into());
            }
            // Feature-gate shader defs (`Q3_WATER`, `Q3_MULTI_LAYER`, `Q3_POM`, `Q3_FOG_VOLUMES`)
            // apply only to `q3_enhanced.wgsl` (forward / deferred main passes), never to the
            // minimal `q3_prepass.wgsl` module.
            if main_pass && fragment.shader == Q3_ENHANCED_SHADER_HANDLE {
                let is_deferred_prepass = has_def(&fragment.shader_defs, "PREPASS_PIPELINE");
                for (bit, def) in Q3EnhancedKey::SHADER_DEFS {
                    if bit == Q3EnhancedKey::DISTANCE_CULL || !key.contains(bit) {
                        continue;
                    }
                    if bit == Q3EnhancedKey::POM && !has_tangents {
                        continue;
                    }
                    if bit == Q3EnhancedKey::FOG_VOLUMES && is_deferred_prepass {
                        continue;
                    }
                    if bit == Q3EnhancedKey::CLASSIC && is_deferred_prepass {
                        continue;
                    }
                    fragment.shader_defs.push(def.into());
                }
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
