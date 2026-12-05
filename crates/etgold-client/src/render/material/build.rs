//! `ShaderDef` -> [`Q3EnhancedMaterial`] construction: uniform extraction, preset flags,
//! Visual Lab surface classification and PBR scalars.

use bevy::pbr::ExtendedMaterial;
use bevy::prelude::*;
use etgold_shader::eval::has_autosprite;
use etgold_shader::{
    AlphaFunc, AlphaGen, BlendFactor, BlendFunc, CullMode, MapSource, RgbGen, ShaderDef,
    ShaderStage, SurfaceParms, TcGen, TcMod,
};

use super::*;
use crate::render::presets::{RenderSettings, VisualPreset};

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
        // `swap`) plus scroll / rotate / turb.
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
    // `rgbGen wave` / `alphaGen wave` run on the GPU from `globals.time`; the static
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

    let alpha_mode = map_alpha_mode(shader);
    if let Some(blend) = world_blend_func(shader) {
        if is_inverse_filter(blend) {
            u.flags |= Q3_FLAG_BASE_INVERT_FILTER | Q3_FLAG_BASE_OPAQUE_ALPHA;
        } else if blend.is_filter()
            || (alpha_mode == AlphaMode::Add
                && blend.src == BlendFactor::One
                && blend.dst == BlendFactor::One
                && shader.distance_cull.is_none())
        {
            // `GL_ONE GL_ONE` (`blendFunc add`) ignores source alpha in OpenGL / id Tech 3, while
            // Bevy's `AlphaMode::Add` premultiplies `color.rgb * color.a`. Force `alpha = 1` so
            // RGBA additive textures such as `models/weapons2/machinegun/f_machinegun.tga` are not
            // multiplied by their alpha channel a second time. `GL_SRC_ALPHA GL_ONE` keeps alpha.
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
    !shader.no_fog || primary_diffuse_stage(shader).is_some_and(|stage| stage.fog == Some(true))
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
/// (Bevy grades plain `StandardMaterial`s only in its HDR tonemapping pass).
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
    let is_arch_micro_surface = matches!(cat, Q3_SURF_STONE | Q3_SURF_WOOD)
        && !lower.contains("door")
        && !lower.contains("window")
        && !lower.contains("frame")
        && !lower.contains("panel")
        && !lower.contains("grate")
        && !lower.contains("vent")
        && !lower.contains("shutter");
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

    // #192 / #18 World-space triplanar close-up micro-detail (zero-mean tiled detail atlas):
    // - Natural organic surfaces (bark/trunks, rocks/cliffs, snow, dirt/terrain) receive full
    //   triplanar micro-detail where 2003 map UVs stretch heavily up close.
    // - Architectural stone, concrete, brick, and wood surfaces receive calibrated subtle tactile
    //   grain (`Q3_META_SUBTLE_MICRO_DETAIL`) so close-up walls feel physical without obscuring
    //   authored mortar/plank seams or shifting original colors.
    // - Crafted metal, doors, windows, grates, frames, panels, signs, and decals stay excluded so
    //   authored hinges, bolts, and typography stay razor-clean.
    if !hint.is_water && !hint.is_glass && !shader.is_sky() && !is_sign_or_decal {
        if !is_crafted_feature && (is_organic_bark || is_natural_terrain) {
            meta |= Q3_META_ALLOW_MICRO_DETAIL;
        } else if is_arch_micro_surface {
            meta |= Q3_META_ALLOW_MICRO_DETAIL | Q3_META_SUBTLE_MICRO_DETAIL;
        }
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
/// normal / metallic-roughness maps, so none are generated for them.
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
    (perceptual_roughness, metallic)
}

/// `StandardMaterial::specular_transmission` of a surface: see-through blended water refracts
/// the scene behind it unless the preset turns water quality off.
pub(super) fn water_transmission(is_water: bool, alpha_mode: AlphaMode, water_quality: f32) -> f32 {
    if is_water && alpha_mode == AlphaMode::Blend && water_quality > 0.05 {
        1.0
    } else {
        0.0
    }
}

/// Assemble a complete [`Q3EnhancedMaterial`] combining Bevy [`StandardMaterial`] PBR properties
/// derived from [`etgold_shader::PbrSurfaceHint`] with [`Q3EnhancedExtension`].
#[must_use]
pub fn build_q3_enhanced_material(inputs: Q3MaterialBuildInputs<'_>) -> Q3EnhancedMaterial {
    build_q3_enhanced_material_with_pbr(inputs, Q3PbrSidecarInputs::default())
}

/// Linear additive brightness gain for stock weapon muzzle-flash shaders (`f_machinegun`,
/// `f_rocketl`, `f_lightning`).
///
/// Stock W:ET authored `f_machinegun.tga` / `f_machinegun1.tga` for sRGB gamma-space
/// `GL_ONE GL_ONE` addition (`max RGB = 183, 153, 95` = linear `0.47, 0.32, 0.11`). In Bevy's
/// linear HDR pipeline under `TonyMcMapface` tonemapping, adding `0.47` linear reads as a faint
/// brownish smudge instead of an incandescent flash; scaling the linear emission restores stock
/// ET fiery contrast in both `ET Gold` (HDR) and `Classic` (SDR).
#[must_use]
pub(super) fn muzzle_flash_additive_gain(shader_name: &str, preset: VisualPreset) -> Option<f32> {
    let lower = shader_name.to_ascii_lowercase();
    if lower.ends_with("/f_machinegun") || lower.ends_with("/f_lightning") {
        Some(match preset {
            VisualPreset::EtGold => 2.4,
            VisualPreset::Classic => 1.45,
        })
    } else if lower.ends_with("/f_rocketl") || lower.ends_with("/rocketl14") {
        Some(match preset {
            VisualPreset::EtGold => 1.8,
            VisualPreset::Classic => 1.15,
        })
    } else {
        None
    }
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
    } else if alpha_mode == AlphaMode::Add
        && let Some(gain) = muzzle_flash_additive_gain(&inputs.shader.name, inputs.settings.preset)
    {
        Color::LinearRgba(LinearRgba::rgb(gain, gain, gain))
    } else {
        Color::WHITE
    };

    // `q3map_surfacelight` only feeds the light compiler in ET; Classic shows no extra glow
    // (stage-level glow is still composited from the shader's own additive stages).
    // Calibrated so only genuinely hot bulbs/flames softly cross the bloom threshold.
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
        specular_transmission: water_transmission(
            hint.is_water,
            alpha_mode,
            inputs.settings.water_quality(),
        ),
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
        global_scene_texture: Some(Q3_GLOBAL_SCENE_TEXTURE_HANDLE),
        detail_atlas_texture: Some(Q3_DETAIL_ATLAS_TEXTURE_HANDLE),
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
