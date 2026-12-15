use bevy::pbr::MaterialExtension;
use bevy::prelude::*;
use bevy::render::render_resource::{
    CompareFunction, Face, RenderPipelineDescriptor, TextureFormat,
};
use bevy::shader::ShaderRef;
use etgold_shader::eval::blend_factor_code;
use etgold_shader::{
    AlphaGen, BlendFactor, BlendFunc, CullMode, DeformVertexes, MapSource, RgbGen, ShaderDef,
    ShaderLibrary, ShaderStage, TcMod, WaveForm, WaveFunc,
};

use super::build::*;
use super::extension::*;
use super::fog_volumes::*;
use super::lightmap_debug::*;
use super::model_cache::*;
use super::stages::*;
use super::sync::*;
use super::*;
use crate::render::presets::{RenderSettings, VisualPreset};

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
    assert_eq!(anim.frame_at_f64(0.05), 0);
    assert_eq!(anim.frame_at_f64(0.15), 1);
    assert_eq!(anim.frame_at_f64(0.25), 2);
    assert_eq!(anim.frame_at_f64(0.35), 0);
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

    // Stock `f_machinegun` (`blendFunc GL_ONE GL_ONE`): must force opaque alpha so Bevy's
    // `AlphaMode::Add` premultiplication (`rgb * a`) does not double-multiply RGBA flash textures;
    // `GL_SRC_ALPHA GL_ONE` must keep its source alpha intact.
    let flashes = library(
        r"
        models/weapons2/machinegun/f_machinegun
        {
            cull disable
            nofog
            sort additive
            {
                animMap 2 models/weapons2/machinegun/f_machinegun.tga models/weapons2/machinegun/f_machinegun1.tga
                blendfunc GL_ONE GL_ONE
            }
        }
        textures/test/src_alpha_add
        {
            {
                map textures/test/glow.tga
                blendfunc GL_SRC_ALPHA GL_ONE
            }
        }
        ",
    );
    let f_mg = flashes
        .get("models/weapons2/machinegun/f_machinegun")
        .expect("f_machinegun");
    assert_eq!(map_alpha_mode(f_mg), AlphaMode::Add);
    let u_mg = extract_q3_uniform(f_mg, false, &RenderSettings::default());
    assert_ne!(u_mg.flags & Q3_FLAG_BASE_OPAQUE_ALPHA, 0);
    assert_ne!(u_mg.flags & Q3_FLAG_FULLBRIGHT, 0);
    let src_alpha_add = flashes
        .get("textures/test/src_alpha_add")
        .expect("src_alpha_add");
    assert_eq!(map_alpha_mode(src_alpha_add), AlphaMode::Add);
    let u_sa = extract_q3_uniform(src_alpha_add, false, &RenderSettings::default());
    assert_eq!(u_sa.flags & Q3_FLAG_BASE_OPAQUE_ALPHA, 0);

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
    assert!(layer_anim.video_map.is_some());
    assert_eq!(layer_anim.video_map.as_deref(), Some("video/etintro.roq"));
}

#[derive(Resource, Default)]
struct LightmapDebugChurn {
    state_changes: usize,
}

#[test]
fn lightmap_debug_ignores_animated_material_writes_and_strips_new_materials() {
    // animated materials mutate `Assets` every frame; lightmap-only mode must only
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

    // Multi-stage terrain specializes `Q3_MULTI_LAYER`, while Classic gamma/SDR grading, tcMod,
    // GPU waves, and non-POM Visual Lab flags stay under uniform control flow on `q3`.
    let lib = library(TERRAIN_SCRIPT);
    let terrain = lib.get("textures/mp_siwa/lmterrain_0to1").expect("terrain");
    let terrain_mat = build_test_material(terrain, true, &enhanced);
    assert!(terrain_mat.extension.params.light_params.y > 0.5);
    assert_eq!(
        key_of(&terrain_mat),
        Q3EnhancedKey {
            bits: Q3EnhancedKey::MULTI_LAYER,
        }
    );
    assert_eq!(
        key_of(&terrain_mat).shader_defs().collect::<Vec<_>>(),
        ["Q3_MULTI_LAYER"]
    );

    let classic_wall = build_test_material(&wall, true, &classic);
    assert_ne!(
        classic_wall.extension.params.flags & (Q3_FLAG_ET_GAMMA_LIGHT | Q3_FLAG_SDR_GRADING),
        0
    );
    assert_eq!(
        key_of(&classic_wall),
        Q3EnhancedKey {
            bits: Q3EnhancedKey::CLASSIC,
        }
    );
    assert_eq!(
        key_of(&classic_wall).shader_defs().collect::<Vec<_>>(),
        ["Q3_CLASSIC"]
    );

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

    // Water specializes `Q3_WATER` so opaque walls never compile the water SSR/wave/foam path.
    let pool = fences.get("textures/test/pool").expect("pool");
    let pool_mat = build_test_material(pool, false, &enhanced);
    assert_ne!(pool_mat.extension.params.flags & Q3_FLAG_IS_WATER, 0);
    assert_ne!(pool_mat.extension.params.flags & Q3_FLAG_HAS_TC_MOD, 0);
    assert_ne!(pool_mat.extension.params.wave_funcs, UVec4::ZERO);
    assert_eq!(
        key_of(&pool_mat),
        Q3EnhancedKey {
            bits: Q3EnhancedKey::WATER,
        }
    );
    assert_eq!(
        key_of(&pool_mat).shader_defs().collect::<Vec<_>>(),
        ["Q3_WATER"]
    );

    // Non-specialized Visual Lab flags stay in the uniform without splitting pipelines, while
    // POM specializes `Q3_POM`.
    let mut lab = build_test_material(&wall, true, &enhanced);
    lab.extension.params.exp_info.x = Q3_EXP_MICRO_DETAIL;
    assert_eq!(key_of(&lab), Q3EnhancedKey::default());
    lab.extension.params.exp_info.x |= Q3_EXP_POM;
    assert_eq!(
        key_of(&lab),
        Q3EnhancedKey {
            bits: Q3EnhancedKey::POM,
        }
    );
    assert_eq!(key_of(&lab).shader_defs().collect::<Vec<_>>(), ["Q3_POM"]);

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
    assert!(matches!(glow.rgb_gen, RgbGen::Wave(_)));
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
    let expected =
        super::super::lighting::multiply_srgb_colors(Color::WHITE, key.flat_tint().expect("flat"));
    assert_eq!(q3.get(&a).expect("variant").base.base_color, expected);
    assert_eq!(
        q3.get(&template).expect("template").base.base_color,
        Color::WHITE
    );

    // Directional (Visual Lab) keys are deterministic and enable the shading flag.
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
    let mut images = Assets::<Image>::default();
    let p1 = cache.placeholder(&mut meshes, &mut std_mats, &mut images);
    let p2 = cache.placeholder(&mut meshes, &mut std_mats, &mut images);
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
    assert_eq!(wall.extension.params.fog_volumes_active, 0);
    assert_eq!(
        key_of(&wall),
        Q3EnhancedKey {
            bits: Q3EnhancedKey::CLASSIC,
        }
    );

    // Global (distance) fog: `nofog` shaders are fogged only through `fog on` stages,
    // routed through `Q3_FLAG_GLOBAL_FOG` with Bevy's `fog_enabled` disabled.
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
    use super::super::fog::{GlobalFogState, SubmersionMedium};
    use super::super::image_quality::RenderCvarState;
    let lib = library(FOG_SCRIPT);
    let settings = RenderSettings::with_preset(VisualPreset::Classic);
    let mut materials = Assets::<Q3EnhancedMaterial>::default();
    let mut images = Assets::<Image>::default();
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

    let decode_col = |images: &Assets<Image>, col: usize| -> Vec4 {
        let img = images
            .get(&Q3_GLOBAL_SCENE_TEXTURE_HANDLE)
            .expect("shared scene texture");
        let data = img.data.as_ref().expect("scene texture bytes");
        let off = col * 8;
        let ch = |i: usize| {
            let bits = u16::from_le_bytes([data[off + i * 2], data[off + i * 2 + 1]]);
            f16_bits_to_f32(bits)
        };
        Vec4::new(ch(0), ch(1), ch(2), ch(3))
    };

    // Stock: nothing to project, no overbright.
    sync_shared_uniforms(
        &mut sync,
        Some(&fog),
        Some(&cvars),
        &mut materials,
        Some(&mut images),
    );
    assert_eq!(decode_col(&images, 0), Vec4::ZERO);
    for id in [wall.id(), glow.id()] {
        let p = &materials.get(id).unwrap().extension.params;
        assert_eq!(p.fog_volumes_active, 0);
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
    sync_shared_uniforms(
        &mut sync,
        Some(&fog),
        Some(&cvars),
        &mut materials,
        Some(&mut images),
    );
    let h0 = decode_col(&images, 0);
    assert_eq!(h0.y, 1.0);
    assert_eq!(h0.w, 1.0);
    let w = materials.get(wall.id()).unwrap();
    assert_eq!(w.extension.params.fog_volumes_active, 1);
    assert_eq!(
        key_of(w),
        Q3EnhancedKey {
            bits: Q3EnhancedKey::FOG_VOLUMES | Q3EnhancedKey::CLASSIC,
        }
    );
    let g = materials.get(glow.id()).unwrap();
    assert_eq!(
        g.extension.params.fog_volumes_active, 0,
        "additive: no fog pass"
    );
    assert_eq!(
        key_of(g),
        Q3EnhancedKey {
            bits: Q3EnhancedKey::CLASSIC,
        }
    );

    // View-global transitions (underwater, water plane, overbright) update ONLY the shared
    // texture without mutating per-material `Q3EnhancedMaterial` assets.
    fog.underwater = true;
    fog.submersion_medium = SubmersionMedium::Water;
    fog.water_surface_y = Some(192.25);
    cvars.brightness.overbright_bits = 2;
    sync_shared_uniforms(
        &mut sync,
        Some(&fog),
        Some(&cvars),
        &mut materials,
        Some(&mut images),
    );
    let h0 = decode_col(&images, 0);
    let h1 = decode_col(&images, 1);
    assert_eq!(h0.y, 2.0);
    assert_eq!(h0.z, 1.0);
    assert!(((h1.x + h1.y) - 192.25).abs() < 1e-3);
    assert_eq!(h1.z, 1.0);
    assert_eq!(
        materials
            .get(wall.id())
            .unwrap()
            .extension
            .params
            .fog_volumes_active,
        1
    );

    // `r_wolffog 0` drops the projection (`RB_FogPass`).
    cvars.wolf_fog = false;
    sync_shared_uniforms(
        &mut sync,
        Some(&fog),
        Some(&cvars),
        &mut materials,
        Some(&mut images),
    );
    assert_eq!(decode_col(&images, 0).w, 0.0);
    assert_eq!(
        materials
            .get(wall.id())
            .unwrap()
            .extension
            .params
            .fog_volumes_active,
        0
    );
    cvars.wolf_fog = true;

    // Back to a map without fog volumes.
    fog.volumes.clear();
    fog.underwater = false;
    fog.submersion_medium = SubmersionMedium::None;
    fog.water_surface_y = None;
    cvars.brightness.overbright_bits = 0;
    sync_shared_uniforms(
        &mut sync,
        Some(&fog),
        Some(&cvars),
        &mut materials,
        Some(&mut images),
    );
    assert_eq!(decode_col(&images, 0), Vec4::ZERO);
    let w = materials.get(wall.id()).unwrap();
    assert_eq!(w.extension.params.fog_volumes_active, 0);
    assert_eq!(
        key_of(w),
        Q3EnhancedKey {
            bits: Q3EnhancedKey::CLASSIC,
        }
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
    assert_eq!(
        Q3EnhancedKey::from_params(&u),
        Q3EnhancedKey {
            bits: Q3EnhancedKey::MULTI_LAYER,
        }
    );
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
    let mut material = plain_q3_material(StandardMaterial::default(), &RenderSettings::default());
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
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("struct Q3FogVolume {"));
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("stage_ext: array<Q3StageExt, 4>,"));
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("global_scene_texture: u32,"));
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("detail_atlas_texture: u32,"));
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("@binding(110)"));
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("@binding(111)"));
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("fn q3_sample_detail_atlas_2d("));
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("fn q3_scene_header0()"));
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("fn q3_scene_fog_volume("));
    // View-global fog volumes no longer bloat per-material `Q3EnhancedUniform`.
    assert!(!Q3_ENHANCED_SHADER_SOURCE.contains("fog_volumes: array<Q3FogVolume"));
    assert!(!Q3_ENHANCED_SHADER_SOURCE.contains("fog_info: vec4<u32>"));
    // The material uses its dedicated minimal prepass shader (LT128 / tcMod cutouts in depth and
    // shadows without recompiling the full 4k-line `q3_enhanced.wgsl`).
    assert!(matches!(
        <Q3EnhancedExtension as MaterialExtension>::prepass_fragment_shader(),
        ShaderRef::Handle(h) if h == Q3_PREPASS_SHADER_HANDLE
    ));
    assert!(Q3_PREPASS_SHADER_BODY.contains("fn q3_prepass_alpha_discard("));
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

    // Water diagnostic mode (`water_debug`, `4` = foam) lives per-material and is wired in
    // `q3_enhanced.wgsl`.
    let params = Q3EnhancedUniform {
        water_debug: 4,
        ..Default::default()
    };
    assert_eq!(params.water_debug, 4);
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("let water_debug = (*q3).water_debug;"));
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
    let (r_no_m, m_no_m) = standard_pbr_scalars(wood, &enhanced, true, false);
    assert_eq!(r_no_m, 1.0);
    assert_eq!(m_no_m, 0.0);

    // With an authored `_m`/`_orm` map, dielectric hint must NOT zero out metallic scalar
    // and EtGold preserves full `1.0` scalar without 0.3x attenuation.
    let (r_with_m, m_with_m) = standard_pbr_scalars(wood, &enhanced, true, true);
    assert_eq!(r_with_m, 1.0);
    assert!(
        (m_with_m - 1.0).abs() < 1e-6,
        "expected full authored metallic scalar 1.0 in EtGold, got {m_with_m}"
    );

    // Classic always forces metallic = 0.0 and omits occlusion_texture.
    let (_, m_classic) = standard_pbr_scalars(wood, &classic, true, true);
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
    assert!((dim.base.emissive.red - 0.75).abs() < 1e-5);

    let hot = build_test_material(
        lib.get("textures/lights/hot_lantern").expect("hot"),
        true,
        &enhanced,
    );
    assert!((hot.base.emissive.red - 2.8).abs() < 1e-5);

    let named = build_test_material(
        lib.get("textures/lights/named_glow_lamp").expect("named"),
        false,
        &enhanced,
    );
    assert!((named.base.emissive.red - 1.25).abs() < 1e-5);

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
    let (_, m_untex) = standard_pbr_scalars(grate, &enhanced, false, false);
    assert!(
        (m_untex - grate.pbr_hint.metallic).abs() < 1e-6,
        "EtGold must restore full bare-metal hint without 0.3x nerf, got {m_untex}"
    );
    let (_, m_tex) = standard_pbr_scalars(grate, &enhanced, true, false);
    assert!((m_tex - 1.0).abs() < 1e-6);
    let (_, m_classic) = standard_pbr_scalars(grate, &classic, false, false);
    assert_eq!(m_classic, 0.0, "Classic must remain strictly non-metallic");

    // Painted military armor (Gold Rush tank/truck) stays dielectric (metallic = 0.0).
    let tank = lib
        .get("models/mapobjects/tanks_sd/churchill_hull")
        .expect("tank");
    assert_eq!(tank.pbr_hint.metallic, 0.0);
    let (_, m_tank) = standard_pbr_scalars(tank, &enhanced, false, false);
    assert_eq!(m_tank, 0.0);
    let (_, m_tank_tex) = standard_pbr_scalars(tank, &enhanced, true, false);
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

    // Shader mirror declares all uniform fields.
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("exp_interior_probe: vec4<f32>"));
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("exp_lg_grad: vec4<f32>"));
}

#[test]
fn specialization_key_derives_feature_bits_and_shader_defs() {
    // Plain uniform has no shader defs.
    let plain = Q3EnhancedUniform::default();
    let plain_key = Q3EnhancedKey::from_params(&plain);
    assert_eq!(plain_key, Q3EnhancedKey::default());
    assert!(plain_key.shader_defs().next().is_none());

    // `FOG_VOLUMES` requires both `Q3_FLAG_FOG_PASS` and at least one active fog volume.
    let fog_flag_only = Q3EnhancedUniform {
        flags: Q3_FLAG_FOG_PASS,
        ..default()
    };
    assert_eq!(
        Q3EnhancedKey::from_params(&fog_flag_only),
        Q3EnhancedKey::default()
    );
    let fog_count_only = Q3EnhancedUniform {
        fog_volumes_active: 1,
        ..default()
    };
    assert_eq!(
        Q3EnhancedKey::from_params(&fog_count_only),
        Q3EnhancedKey::default()
    );
    let fog_active = Q3EnhancedUniform {
        flags: Q3_FLAG_FOG_PASS,
        fog_volumes_active: 1,
        ..default()
    };
    let fog_key = Q3EnhancedKey::from_params(&fog_active);
    assert!(fog_key.contains(Q3EnhancedKey::FOG_VOLUMES));
    assert_eq!(
        fog_key.shader_defs().collect::<Vec<_>>(),
        ["Q3_FOG_VOLUMES"]
    );

    // Combined feature bits emit all matching shader defs in canonical table order.
    let combined = Q3EnhancedUniform {
        flags: Q3_FLAG_DISTANCE_CULL | Q3_FLAG_IS_WATER | Q3_FLAG_FOG_PASS,
        fog_volumes_active: 1,
        light_params: Vec4::new(1.0, 2.0, 0.0, 0.0),
        exp_info: UVec4::new(Q3_EXP_POM, 0, 0, 0),
        ..default()
    };
    let key = Q3EnhancedKey::from_params(&combined);
    let expected_bits = Q3EnhancedKey::DISTANCE_CULL
        | Q3EnhancedKey::WATER
        | Q3EnhancedKey::MULTI_LAYER
        | Q3EnhancedKey::POM
        | Q3EnhancedKey::FOG_VOLUMES;
    assert!(key.contains(expected_bits));
    assert_eq!(
        key.shader_defs().collect::<Vec<_>>(),
        [
            "Q3_DISTANCE_CULL",
            "Q3_WATER",
            "Q3_MULTI_LAYER",
            "Q3_POM",
            "Q3_FOG_VOLUMES",
        ]
    );

    // Performance optimizations wired in `q3_enhanced.wgsl`.
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("fn q3_ensure_ceiling_taps("));
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("fn q3_noise2_grad("));
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("fn q3_detail_height_grad_2d("));
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("const Q3_WATER_SPREAD_CS:"));
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("fn q3_srgb_encode_fast("));
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("fn q3_srgb_decode_fast("));
    assert!(Q3_ENHANCED_SHADER_SOURCE.contains("let clip_origin = view.clip_from_world"));
}

#[test]
fn shared_scene_texture_round_trips_view_global_state_and_fog_volumes() {
    // Removing view-global fog volumes & fields cuts >500 bytes from `Q3EnhancedUniform`.
    assert!(
        std::mem::size_of::<Q3EnhancedUniform>() <= 1088,
        "Q3EnhancedUniform should stay lean after moving view-global state out, got {}",
        std::mem::size_of::<Q3EnhancedUniform>()
    );
    assert_eq!(
        Q3EnhancedExtension::default().global_scene_texture,
        Some(Q3_GLOBAL_SCENE_TEXTURE_HANDLE)
    );
    assert_eq!(
        Q3EnhancedExtension::default().detail_atlas_texture,
        Some(Q3_DETAIL_ATLAS_TEXTURE_HANDLE)
    );

    let vol = Q3FogVolumeUniform {
        mins: Vec4::new(-12_345.625, -4_096.125, 128.375, 1.0 / 512.0),
        maxs: Vec4::new(16_383.875, 8_192.25, 256.5, 1.0),
        surface: Vec4::new(0.0, 0.0, 1.0, -24_576.75),
        color: Vec4::new(0.2, 0.3, 0.4, 1.0),
    };
    let ceiling_bounds = Vec4::new(-48_768.25, 49_120.75, 1.0 / 8_192.0, 1.0 / 8_192.0);
    let shared = Q3SharedUniforms {
        fog_volumes: vec![vol],
        overbright_bits: 2.0,
        underwater_medium: 3,
        water_surface_y: -3_456.875,
        water_surface_valid: 1,
        night_q: 32_768,
        wetness_scale: 0.75,
        ceiling_bounds,
    };
    let img = build_q3_global_scene_image(&shared);
    assert_eq!(img.texture_descriptor.size.width, Q3_GLOBAL_SCENE_TEX_WIDTH);
    assert_eq!(img.texture_descriptor.size.height, 1);
    assert_eq!(img.texture_descriptor.format, TextureFormat::Rgba16Float);
    let data = img.data.as_ref().expect("encoded bytes");
    assert_eq!(data.len(), Q3_GLOBAL_SCENE_TEX_WIDTH as usize * 8);

    let col = |c: usize| -> Vec4 {
        let off = c * 8;
        let ch = |i: usize| {
            let bits = u16::from_le_bytes([data[off + i * 2], data[off + i * 2 + 1]]);
            f16_bits_to_f32(bits)
        };
        Vec4::new(ch(0), ch(1), ch(2), ch(3))
    };

    let h0 = col(0);
    assert!((h0.x - 0.5).abs() < 1e-3);
    assert_eq!(h0.y, 2.0);
    assert_eq!(h0.z, 3.0);
    assert_eq!(h0.w, 1.0);

    let h1 = col(1);
    assert!(((h1.x + h1.y) - (-3_456.875)).abs() < 1e-2);
    assert_eq!(h1.z, 1.0);
    assert!((h1.w - 0.75).abs() < 1e-3);

    // Double-f16 fog volume unpacks matching `q3_scene_fog_volume` in `q3_enhanced.wgsl`.
    let t0 = col(2);
    let t1 = col(3);
    let t2 = col(4);
    let t3 = col(5);
    let t4 = col(6);
    let t5 = col(7);
    let mins = t0 + t1;
    let maxs = (t2.truncate() + t3.truncate()).extend(t2.w);
    let surface = t4.truncate().extend(t4.w + t3.w);
    assert!((mins.truncate() - vol.mins.truncate()).length() < 0.02);
    assert!((mins.w - vol.mins.w).abs() < 1e-5);
    assert!((maxs.truncate() - vol.maxs.truncate()).length() < 0.02);
    assert_eq!(maxs.w, 1.0);
    assert!((surface.truncate() - vol.surface.truncate()).length() < 1e-3);
    assert!((surface.w - vol.surface.w).abs() < 0.02);
    assert!((t5 - vol.color).length() < 1e-3);

    // Double-f16 ceiling bounds unpacks matching `q3_scene_ceiling_bounds` in `q3_enhanced.wgsl`.
    let c0 = col(50);
    let c1 = col(51);
    let decoded_bounds = Vec4::new(
        c0.x + c0.y,
        c0.z + c0.w,
        (c1.x + c1.y) * (1.0 / 4096.0),
        (c1.z + c1.w) * (1.0 / 4096.0),
    );
    assert!((decoded_bounds.x - ceiling_bounds.x).abs() < 0.05);
    assert!((decoded_bounds.y - ceiling_bounds.y).abs() < 0.05);
    assert!((decoded_bounds.z - ceiling_bounds.z).abs() < 1e-7);
    assert!((decoded_bounds.w - ceiling_bounds.w).abs() < 1e-7);
}
