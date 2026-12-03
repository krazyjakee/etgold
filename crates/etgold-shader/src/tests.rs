use std::collections::HashSet;
use std::path::PathBuf;

use glam::Vec3;

use crate::parser::parse_shader_script_with_warnings;
use crate::{
    AlphaFunc, AlphaGen, BlendFactor, BlendFunc, CullMode, DeformVertexes, DepthFunc, FogParms,
    MapSource, MaterialClass, PbrSurfaceHint, RgbGen, ShaderLibrary, SkyFogParms, SkyParms,
    SortKey, SunLightDef, SurfaceParms, TcGen, TcMod, WaveForm, WaveFunc, normalize_shader_name,
    parse_shader_script,
};

fn approx_eq(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

#[test]
fn parses_comments_and_multistage_shader() {
    let script = r#"
        // Leading line comment
        /* Multi-line
           block comment with { braces } inside */
        textures/test/goldrush_wall
        {
            qer_editorimage textures/test/wall_ed.tga // inline comment
            cull disable /* inline block comment */
            sort decal
            polygonOffset
            surfaceparm solid
            surfaceparm metalsteps
            surfaceparm nomarks

            { // stage opening with inline directive
                map textures/test/wall_base.tga
                rgbGen identityLighting
                tcMod scale .5 .5
                tcMod scroll 0.01 -0.02
            }
            {
                map $lightmap
                blendFunc filter
                rgbGen identity
                depthFunc equal
            }
            {
                clampMap textures/test/wall_glow.tga
                blendFunc GL_SRC_ALPHA GL_ONE
                alphaFunc GE128
                depthWrite
                rgbGen const (0.8 0.5 0.2)
                alphaGen wave sin 0.5 0.5 0 0.25
                tcGen environment
                tcMod rotate 45
                tcMod stretch triangle 1 0.1 0 0.5
                tcMod turb 0 0.25 0 0.1
                tcMod transform 1 0 0 1 -0.5 -0.5
            }
        }
    "#;

    let shaders = parse_shader_script(script);
    assert_eq!(shaders.len(), 1);
    let s = &shaders[0];
    assert_eq!(s.name, "textures/test/goldrush_wall");
    assert_eq!(s.cull, CullMode::None);
    assert_eq!(s.sort, SortKey::DECAL);
    assert!(s.polygon_offset);
    assert_eq!(s.editor_image.as_deref(), Some("textures/test/wall_ed.tga"));
    assert!(s.surface_parms.contains(SurfaceParms::SOLID));
    assert!(s.surface_parms.contains(SurfaceParms::METALSTEPS));
    assert!(s.surface_parms.contains(SurfaceParms::NOMARKS));
    assert_eq!(s.stages.len(), 3);

    // Stage 0: opaque diffuse
    let st0 = &s.stages[0];
    assert_eq!(
        st0.map,
        Some(MapSource::Map("textures/test/wall_base.tga".to_owned()))
    );
    assert_eq!(st0.blend_func, None);
    assert!(st0.depth_write);
    assert_eq!(st0.rgb_gen, RgbGen::IdentityLighting);
    assert_eq!(
        st0.tc_mods,
        vec![
            TcMod::Scale { s: 0.5, t: 0.5 },
            TcMod::Scroll { s: 0.01, t: -0.02 },
        ]
    );

    // Stage 1: lightmap filter
    let st1 = &s.stages[1];
    assert_eq!(st1.map, Some(MapSource::Lightmap));
    assert_eq!(st1.blend_func, Some(BlendFunc::FILTER));
    assert!(!st1.depth_write);
    assert_eq!(st1.depth_func, DepthFunc::Equal);
    assert_eq!(st1.tc_gen, TcGen::Lightmap);

    // Stage 2: additive glow with explicit depthWrite and full tcMod suite
    let st2 = &s.stages[2];
    assert_eq!(
        st2.map,
        Some(MapSource::ClampMap(
            "textures/test/wall_glow.tga".to_owned()
        ))
    );
    assert_eq!(
        st2.blend_func,
        Some(BlendFunc::new(BlendFactor::SrcAlpha, BlendFactor::One))
    );
    assert_eq!(st2.alpha_func, Some(AlphaFunc::Ge128));
    assert!(st2.depth_write);
    assert_eq!(st2.rgb_gen, RgbGen::Const(Vec3::new(0.8, 0.5, 0.2)));
    assert_eq!(
        st2.alpha_gen,
        AlphaGen::Wave(WaveForm {
            func: WaveFunc::Sin,
            base: 0.5,
            amplitude: 0.5,
            phase: 0.0,
            freq: 0.25,
        })
    );
    assert_eq!(st2.tc_gen, TcGen::Environment);
    assert_eq!(st2.tc_mods.len(), 4);
    assert_eq!(st2.tc_mods[0], TcMod::Rotate(45.0));
    assert_eq!(
        st2.tc_mods[1],
        TcMod::Stretch(WaveForm {
            func: WaveFunc::Triangle,
            base: 1.0,
            amplitude: 0.1,
            phase: 0.0,
            freq: 0.5,
        })
    );
    assert_eq!(
        st2.tc_mods[2],
        TcMod::Turb {
            base: 0.0,
            amplitude: 0.25,
            phase: 0.0,
            freq: 0.1,
        }
    );
    assert_eq!(
        st2.tc_mods[3],
        TcMod::Transform {
            m00: 1.0,
            m01: 0.0,
            m10: 0.0,
            m11: 1.0,
            t0: -0.5,
            t1: -0.5,
        }
    );
}

#[test]
fn parses_skyparms_q3map_sunext_and_sun_direction() {
    let script = r#"
        textures/skies/custom_sky
        {
            surfaceparm sky
            surfaceparm noimpact
            surfaceparm nolightmap
            skyParms textures/skies/env/oasis 512 -
            q3map_sunExt 1.0 0.9 0.75 240 90 45 2.5 16
        }
    "#;

    let shaders = parse_shader_script(script);
    assert_eq!(shaders.len(), 1);
    let s = &shaders[0];
    assert!(s.is_sky());
    assert_eq!(s.sort, SortKey::SKY);
    assert_eq!(
        s.sky_parms,
        Some(SkyParms {
            farbox: Some("textures/skies/env/oasis".to_owned()),
            cloud_height: 512.0,
            nearbox: None,
        })
    );

    let sun = s.sun_light.expect("sun_light should be parsed");
    assert_eq!(
        sun,
        SunLightDef {
            color: Vec3::new(1.0, 0.9, 0.75),
            intensity: 240.0,
            yaw_deg: 90.0,
            pitch_deg: 45.0,
            deviance: Some(2.5),
            samples: Some(16),
        }
    );

    let dir = sun.sun_direction_zup();
    let expected = Vec3::new(
        0.0,
        std::f32::consts::FRAC_1_SQRT_2,
        std::f32::consts::FRAC_1_SQRT_2,
    );
    assert!(approx_eq(dir.x, expected.x, 1e-5));
    assert!(approx_eq(dir.y, expected.y, 1e-5));
    assert!(approx_eq(dir.z, expected.z, 1e-5));

    // Straight up sun (pitch = 90)
    let zenith = SunLightDef {
        color: Vec3::ONE,
        intensity: 100.0,
        yaw_deg: 0.0,
        pitch_deg: 90.0,
        deviance: None,
        samples: None,
    }
    .sun_direction_zup();
    assert!(approx_eq(zenith.x, 0.0, 1e-5));
    assert!(approx_eq(zenith.y, 0.0, 1e-5));
    assert!(approx_eq(zenith.z, 1.0, 1e-5));
}

#[test]
fn parses_fogparms_deformvertexes_animmap_and_tcgen_vector() {
    let script = r#"
        textures/sfx/complex_fx
        {
            surfaceparm fog
            surfaceparm trans
            surfaceparm nonsolid
            fogParms ( 0.25 0.35 0.45 ) 1024
            deformVertexes wave 128 sin 0 4 0 0.5
            deformVertexes autoSprite
            deformVertexes autoSprite2
            deformVertexes bulge 10 20 3
            deformVertexes move 1 2 3 sawtooth 0 5 0.25 1.5
            deformVertexes normal 0.5 2.0
            deformVertexes projectionShadow
            {
                animMap 8 textures/sfx/f1.tga textures/sfx/f2.tga textures/sfx/f3.tga
                blendFunc blend
                tcGen vector ( 0.01 0 0 ) ( 0 0.01 0 )
            }
            {
                map $whiteimage
                blendFunc add
            }
        }

        textures/sfx/bare_fog
        {
            fogparms 0.1 0.2 0.3 512
        }
    "#;

    let shaders = parse_shader_script(script);
    assert_eq!(shaders.len(), 2);

    let s = &shaders[0];
    assert_eq!(
        s.fog_parms,
        Some(FogParms {
            color: Vec3::new(0.25, 0.35, 0.45),
            depth_for_opaque: 1024.0,
        })
    );
    assert_eq!(s.deform_vertexes.len(), 7);
    assert_eq!(
        s.deform_vertexes[0],
        DeformVertexes::Wave {
            div: 128.0,
            wave: WaveForm {
                func: WaveFunc::Sin,
                base: 0.0,
                amplitude: 4.0,
                phase: 0.0,
                freq: 0.5,
            },
        }
    );
    assert_eq!(s.deform_vertexes[1], DeformVertexes::AutoSprite);
    assert_eq!(s.deform_vertexes[2], DeformVertexes::AutoSprite2);
    assert_eq!(
        s.deform_vertexes[3],
        DeformVertexes::Bulge {
            width: 10.0,
            height: 20.0,
            speed: 3.0,
        }
    );
    assert_eq!(
        s.deform_vertexes[4],
        DeformVertexes::Move {
            offset: Vec3::new(1.0, 2.0, 3.0),
            wave: WaveForm {
                func: WaveFunc::Sawtooth,
                base: 0.0,
                amplitude: 5.0,
                phase: 0.25,
                freq: 1.5,
            },
        }
    );
    assert_eq!(
        s.deform_vertexes[5],
        DeformVertexes::Normal {
            amplitude: 0.5,
            frequency: 2.0,
        }
    );
    assert_eq!(s.deform_vertexes[6], DeformVertexes::ProjectionShadow);

    assert_eq!(
        s.stages[0].map,
        Some(MapSource::AnimMap {
            frequency: 8.0,
            frames: vec![
                "textures/sfx/f1.tga".to_owned(),
                "textures/sfx/f2.tga".to_owned(),
                "textures/sfx/f3.tga".to_owned(),
            ],
        })
    );
    assert_eq!(
        s.stages[0].tc_gen,
        TcGen::Vector {
            s: Vec3::new(0.01, 0.0, 0.0),
            t: Vec3::new(0.0, 0.01, 0.0),
        }
    );
    assert_eq!(s.stages[1].map, Some(MapSource::WhiteImage));
    assert_eq!(s.stages[1].blend_func, Some(BlendFunc::ADD));

    assert_eq!(
        shaders[1].fog_parms,
        Some(FogParms {
            color: Vec3::new(0.1, 0.2, 0.3),
            depth_for_opaque: 512.0,
        })
    );
}

#[test]
fn parses_implicit_directives_and_all_surfaceparms_and_sorts() {
    let script = r#"
        textures/alpha/wire
        {
            surfaceparm solid
            surfaceparm lava
            surfaceparm slime
            surfaceparm water
            surfaceparm fog
            surfaceparm areaportal
            surfaceparm playerclip
            surfaceparm monsterclip
            surfaceparm nodrop
            surfaceparm origin
            surfaceparm detail
            surfaceparm structural
            surfaceparm trans
            surfaceparm ladder
            surfaceparm nodamage
            surfaceparm slick
            surfaceparm sky
            surfaceparm nodraw
            surfaceparm pointlight
            surfaceparm nolightmap
            surfaceparm nodlight
            surfaceparm nosteps
            surfaceparm metalsteps
            surfaceparm woodsteps
            surfaceparm grasssteps
            surfaceparm gravelsteps
            surfaceparm carpetsteps
            surfaceparm snowsteps
            surfaceparm roofsteps
            surfaceparm rubblesteps
            surfaceparm glass
            surfaceparm alphashadow
            surfaceparm noimpact
            surfaceparm nomarks
            surfaceparm nonsolid
            surfaceparm stonesteps
            implicitMask -
        }

        textures/test/implicit_map
        {
            sort 12
            implicitMap textures/test/custom.tga
        }

        textures/test/implicit_blend
        {
            sort underwater
            implicitBlend -
        }
    "#;

    let shaders = parse_shader_script(script);
    assert_eq!(shaders.len(), 3);
    assert_eq!(shaders[0].surface_parms, SurfaceParms::all());
    assert_eq!(
        shaders[0].stages[0].map,
        Some(MapSource::ImplicitMask("textures/alpha/wire".to_owned()))
    );
    assert_eq!(shaders[0].stages[0].alpha_func, Some(AlphaFunc::Ge128));

    assert_eq!(shaders[1].sort, SortKey(12.0));
    assert_eq!(
        shaders[1].stages[0].map,
        Some(MapSource::ImplicitMap(
            "textures/test/custom.tga".to_owned()
        ))
    );

    assert_eq!(shaders[2].sort, SortKey::UNDERWATER);
    assert_eq!(
        shaders[2].stages[0].map,
        Some(MapSource::ImplicitBlend(
            "textures/test/implicit_blend".to_owned()
        ))
    );
    assert_eq!(shaders[2].stages[0].blend_func, Some(BlendFunc::BLEND));
    assert!(!shaders[2].stages[0].depth_write);
}

#[test]
fn waveform_evaluate_matches_q3_curves() {
    let sin_w = WaveForm {
        func: WaveFunc::Sin,
        base: 1.0,
        amplitude: 0.5,
        phase: 0.0,
        freq: 1.0,
    };
    assert!(approx_eq(sin_w.evaluate(0.0), 1.0, 1e-5));
    assert!(approx_eq(sin_w.evaluate(0.25), 1.5, 1e-5));
    assert!(approx_eq(sin_w.evaluate(0.5), 1.0, 1e-5));
    assert!(approx_eq(sin_w.evaluate(0.75), 0.5, 1e-5));

    let tri_w = WaveForm {
        func: WaveFunc::Triangle,
        base: 0.0,
        amplitude: 1.0,
        phase: 0.0,
        freq: 1.0,
    };
    assert!(approx_eq(tri_w.evaluate(0.0), 0.0, 1e-5));
    assert!(approx_eq(tri_w.evaluate(0.25), 1.0, 1e-5));
    assert!(approx_eq(tri_w.evaluate(0.5), 0.0, 1e-5));
    assert!(approx_eq(tri_w.evaluate(0.75), -1.0, 1e-5));

    let sq_w = WaveForm {
        func: WaveFunc::Square,
        base: 0.5,
        amplitude: 0.5,
        phase: 0.0,
        freq: 2.0,
    };
    assert!(approx_eq(sq_w.evaluate(0.1), 1.0, 1e-5));
    assert!(approx_eq(sq_w.evaluate(0.3), 0.0, 1e-5));

    let saw_w = WaveForm {
        func: WaveFunc::Sawtooth,
        base: 0.0,
        amplitude: 2.0,
        phase: 0.0,
        freq: 1.0,
    };
    assert!(approx_eq(saw_w.evaluate(0.25), 0.5, 1e-5));
    assert!(approx_eq(saw_w.evaluate(0.75), 1.5, 1e-5));

    let isaw_w = WaveForm {
        func: WaveFunc::InverseSawtooth,
        base: 0.0,
        amplitude: 2.0,
        phase: 0.0,
        freq: 1.0,
    };
    assert!(approx_eq(isaw_w.evaluate(0.25), 1.5, 1e-5));
    assert!(approx_eq(isaw_w.evaluate(0.75), 0.5, 1e-5));

    let noise_w = WaveForm {
        func: WaveFunc::Noise,
        base: 0.5,
        amplitude: 0.5,
        phase: 0.1,
        freq: 3.0,
    };
    let n1 = noise_w.evaluate(1.23);
    let n2 = noise_w.evaluate(1.23);
    assert_eq!(n1, n2);
    assert!((0.0..=1.0).contains(&n1));

    // Guard against non-finite inputs
    assert_eq!(sin_w.evaluate(f32::NAN), 1.0);
}

#[test]
fn derives_pbr_surface_hints_for_distinct_materials() {
    let script = r#"
        textures/liquids/river_water
        {
            surfaceparm water
            surfaceparm trans
            { map textures/liquids/river.tga }
        }

        textures/glass/bunker_window
        {
            surfaceparm glass
            surfaceparm trans
            {
                map textures/glass/bunker.tga
                blendFunc blend
            }
        }

        textures/props/chrome_pipe
        {
            surfaceparm metalsteps
            {
                map textures/props/chrome.tga
                tcGen environment
            }
        }

        textures/lights/ceiling_lamp
        {
            q3map_surfacelight 500
            {
                map textures/lights/lamp.tga
                blendFunc add
            }
        }

        textures/terrain/muddy_gravel
        {
            surfaceparm gravelsteps
            { map textures/terrain/gravel.tga }
        }
    "#;

    let shaders = parse_shader_script(script);
    assert_eq!(shaders.len(), 5);

    let water = shaders[0].pbr_hint;
    assert!(water.is_water);
    assert!(!water.is_glass);
    assert!(water.roughness < 0.15);

    let glass = shaders[1].pbr_hint;
    assert!(glass.is_glass);
    assert!(!glass.is_water);
    assert!(glass.roughness < 0.10);
    assert!(glass.reflectance >= 0.70);

    let metal = shaders[2].pbr_hint;
    assert!(metal.metallic >= 0.85);
    assert!(metal.roughness <= 0.25);

    let lamp = shaders[3].pbr_hint;
    assert!(lamp.is_emissive);

    let gravel = shaders[4].pbr_hint;
    assert!(gravel.roughness >= 0.85);
    assert_eq!(gravel.metallic, 0.0);
    assert!(!gravel.is_emissive);
    assert_eq!(PbrSurfaceHint::derive(&shaders[4]), gravel);
}

#[test]
fn puddle_ice_and_riverbed_shaders_are_not_misclassified_as_water() {
    let script = r#"
        textures/radar/road_puddle1
        {
            surfaceparm trans
            surfaceparm splash
            {
                map textures/effects/envmap_radar.tga
                tcGen environment
            }
            {
                map textures/liquids_sd/puddle_specular.tga
                blendFunc GL_SRC_ALPHA GL_ONE
                tcGen environment
            }
            {
                map textures/temperate_sd/road_puddle1.tga
                blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
            }
            {
                map $lightmap
                blendFunc GL_DST_COLOR GL_ZERO
            }
        }

        textures/snow_sd/icelake2
        {
            surfaceparm slick
            surfaceparm trans
            {
                map textures/snow_sd/icelake2.tga
                blendFunc blend
            }
        }

        textures/fueldump/riverbed
        {
            {
                map textures/stone/mxdebri0_riverbed.tga
                rgbGen vertex
            }
        }
    "#;
    let shaders = parse_shader_script(script);
    assert_eq!(shaders.len(), 3);
    assert!(
        !shaders[0].pbr_hint.is_water,
        "road puddle must not be water"
    );
    assert!(
        !shaders[0].pbr_hint.is_emissive,
        "road puddle pre-mask specular stage must not be emissive"
    );
    assert_eq!(shaders[0].pbr_hint.metallic, 0.0);
    assert!(
        !shaders[1].pbr_hint.is_water,
        "slick ice lake must not be water"
    );
    assert!(
        !shaders[2].pbr_hint.is_water,
        "stone riverbed must not be water"
    );
}

#[test]
fn resilient_against_malformed_scripts_and_unknown_directives() {
    let messy = r#"
        }}}
        { unnamed_block_should_be_skipped }
        stray_orphan_token
        textures/messy/broken_script
        {
            totallyUnknownDirective foo bar
            totallyUnknownDirective baz qux
            surfaceparm bogusCustomParm
            cull weirdMode
            sort notANumber
            deformVertexes wave
            fogParms ( 1 2 )
            {
                blenfunc blend
                blenfunc add
                map textures/messy/ok.tga
                rgbGen unknownMode 1 2 3
                tcMod scroll not_a_float
                { nested_garbage }
            }
        }
        textures/messy/unterminated
        {
            map_typo foo
            {
                map textures/messy/tail.tga
        /* unterminated block comment at EOF
    "#;

    let shaders = parse_shader_script(messy);
    assert_eq!(shaders.len(), 2);
    assert_eq!(shaders[0].name, "textures/messy/broken_script");
    assert_eq!(shaders[0].stages.len(), 1);
    assert_eq!(
        shaders[0].stages[0].map,
        Some(MapSource::Map("textures/messy/ok.tga".to_owned()))
    );
    assert_eq!(shaders[1].name, "textures/messy/unterminated");
    assert_eq!(shaders[1].stages.len(), 1);
    assert_eq!(
        shaders[1].stages[0].map,
        Some(MapSource::Map("textures/messy/tail.tga".to_owned()))
    );
}

#[test]
fn library_case_insensitive_lookup_and_default_fallback() {
    assert_eq!(
        normalize_shader_name(r"  /Textures\Goldrush\Wall_01.TGA "),
        "textures/goldrush/wall_01"
    );
    assert_eq!(
        normalize_shader_name("TEXTURES/SKIES/NIGHT.jpg"),
        "textures/skies/night"
    );

    let mut lib = ShaderLibrary::new();
    let count = lib.add_script(
        r#"
        textures/Castle/Stone_Wall.tga
        {
            surfaceparm solid
            surfaceparm nomarks
            {
                map textures/Castle/Stone_Wall.tga
            }
        }
    "#,
    );
    assert_eq!(count, 1);
    assert_eq!(lib.len(), 1);
    assert!(!lib.is_empty());

    assert!(lib.get("textures/castle/stone_wall").is_some());
    assert!(lib.get("TEXTURES\\CASTLE\\STONE_WALL.JPG").is_some());
    assert!(lib.get("textures/castle/stone_wall.tga").is_some());
    assert!(lib.get("textures/missing/foo").is_none());

    let fallback = ShaderLibrary::default_for_texture("Textures/Metal/Grate_01.tga");
    assert_eq!(fallback.name, "textures/metal/grate_01");
    assert_eq!(fallback.surface_parms, SurfaceParms::SOLID);
    assert_eq!(fallback.cull, CullMode::Front);
    assert_eq!(fallback.sort, SortKey::OPAQUE);
    assert_eq!(fallback.stages.len(), 2);
    assert_eq!(
        fallback.stages[0].map,
        Some(MapSource::Map("textures/metal/grate_01".to_owned()))
    );
    assert_eq!(fallback.stages[1].map, Some(MapSource::Lightmap));
    assert_eq!(fallback.stages[1].blend_func, Some(BlendFunc::FILTER));
    assert!(fallback.pbr_hint.metallic >= 0.75);

    assert_eq!(lib.get_or_default("textures/metal/grate_01.tga"), fallback);
    assert!(matches!(
        lib.get_or_default_cow("textures/castle/stone_wall"),
        std::borrow::Cow::Borrowed(_)
    ));
    assert!(matches!(
        lib.get_or_default_cow("textures/metal/grate_01.tga"),
        std::borrow::Cow::Owned(_)
    ));
}

fn local_et_dir() -> Option<PathBuf> {
    std::env::var_os("ETGOLD_ET_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join("etlegacy")))
}

#[test]
fn parses_all_pak0_shaders_when_local_etlegacy_present() {
    let Some(et_dir) = local_et_dir() else {
        return;
    };
    let pak0 = et_dir.join("etmain/pak0.pk3");
    if !pak0.is_file() {
        return;
    }

    let cfg = etgold_vfs::VfsConfig::new(et_dir, "", "etmain");
    let vfs = etgold_vfs::Vfs::mount(cfg).expect("failed to mount local etlegacy VFS");
    let library = ShaderLibrary::load_from_vfs(&vfs);

    // Stock W:ET pak0.pk3 contains over 1,500 shader definitions across ~105 scripts/*.shader files.
    assert!(
        library.len() > 1000,
        "expected > 1000 shaders from pak0.pk3, got {}",
        library.len()
    );

    // Verify iconic stock W:ET shaders parsed cleanly
    let goldrush_sky = library
        .get("textures/skies/sd_goldrush")
        .expect("textures/skies/sd_goldrush missing");
    assert!(goldrush_sky.is_sky());
    assert!(goldrush_sky.sun_light.is_some());
    assert_eq!(
        goldrush_sky.sun_shader.as_deref(),
        Some("textures/skies_sd/full_moon2")
    );
    assert!(goldrush_sky.sky_parms.is_some());
    assert!(goldrush_sky.stages.len() >= 3);

    let lake = library
        .get("textures/liquids/lake_m01.tga")
        .expect("textures/liquids/lake_m01 missing");
    assert!(lake.surface_parms.contains(SurfaceParms::WATER));
    assert!(lake.pbr_hint.is_water);
    assert_eq!(lake.cull, CullMode::None);

    let caulk = library
        .get("textures/common/caulk")
        .expect("textures/common/caulk missing");
    assert!(caulk.is_nodraw());

    // q3map_baseshader is recorded and resolved for the oasis (mp_siwa) terrain shaders.
    let terrain = library
        .get("textures/mp_siwa/lmterrain_0to1")
        .expect("textures/mp_siwa/lmterrain_0to1 missing");
    assert_eq!(
        terrain.base_shader.as_deref(),
        Some("textures/mp_siwa/lmterrain_base")
    );
    assert_eq!(terrain.stages.len(), 4);
    assert_eq!(terrain.stages[1].alpha_gen, AlphaGen::Vertex);
    assert!(terrain.stages[3].is_detail);
    assert!(terrain.surface_parms.contains(SurfaceParms::GRAVELSTEPS));

    let siwa_sky = library
        .get("textures/siwa_skyboxes_sd/sd_siwa")
        .expect("textures/siwa_skyboxes_sd/sd_siwa missing");
    assert!(siwa_sky.sky_fog.is_some());

    // Every stock script parses without a single WARN.
    let mut warned = HashSet::new();
    for path in vfs
        .list_files("scripts", Some("shader"))
        .expect("list scripts/*.shader")
    {
        let bytes = vfs.read_bytes(&path).expect("read shader script");
        let source = String::from_utf8_lossy(&bytes);
        let _ = parse_shader_script_with_warnings(&source, &mut warned);
    }
    let mut keys: Vec<_> = warned.into_iter().collect();
    keys.sort();
    assert!(
        keys.is_empty(),
        "stock shader scripts emitted warnings: {keys:?}"
    );
}

#[test]
fn parses_stock_directives_and_script_quirks_without_warnings() {
    let script = r#"
        textures/quirks/sky
        {
            nopicmips
            skyfogvars ( 0.77 0.64 0.46 ) .01
            skyparms - 200 -
            surfaceparm sky
        }
        textures/quirks/terrain_0to1
        {
            q3map_baseshader textures/quirks/terrain_base
            surfaceparm grassteps
            surfaceparm stoneteps
            surfaceparm stonesteps
            surfaceparm rocksteps
            surfaceparm metal
            surfaceparm wood
            surfaceparm noclip
            surfaceparm nopicmip
            surfaceparm rubble
            surfaceparm slag
            surfaceparm landmine
            {
                map textures/quirks/a.tga
            }
        }
        models/multiplayer/flagpole/disc
        {
            {
                clampmap models/multiplayer/flagpole/disc.tga
                rgbGen lightingDiffuse
                tcMod rotate 30
                blenfunc blend
            }
        }
        models/multiplayer/flagpole/flagpole
        {
            {
                map models/mapobjects/blitz_sd/blitz_sd_s.tga
                blendFunc GL_ONE GL_ONE_MINUS_SRC_ALPHA
                rgbgen environment
            }
        }
        quotidian/gfx/barricade
        {
            nomipmaps
            nopicmip
            {
                quotidian/gfx/barricade.tga
                blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
                rgbGen vertex
            }
        }
        models/lighthouse/seamine
        {
            {
                map textures/effects/tinfx.tga
                rgbGen vertex
                alphaGen const 0.5
                tcGen environment
            }
            {
                //implicitMap models/lighthouse/minemetal.tga
                models/lighthouse/minemetal.tga
                blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
                alphaGen const 0.25
                rgbGen vertex
            }
        }
    "#;

    let mut warned = HashSet::new();
    let shaders = parse_shader_script_with_warnings(script, &mut warned);
    assert!(warned.is_empty(), "unexpected warnings: {warned:?}");
    assert_eq!(shaders.len(), 6);

    let sky = &shaders[0];
    assert!(sky.no_picmip);
    assert_eq!(
        sky.sky_fog,
        Some(SkyFogParms {
            color: Vec3::new(0.77, 0.64, 0.46),
            density: 0.01,
        })
    );
    assert!(sky.is_sky());

    let terrain = &shaders[1];
    assert_eq!(
        terrain.base_shader.as_deref(),
        Some("textures/quirks/terrain_base")
    );
    let p = terrain.surface_parms;
    assert!(p.contains(SurfaceParms::GRASSSTEPS));
    assert!(p.contains(SurfaceParms::STONESTEPS));
    assert!(p.contains(SurfaceParms::METALSTEPS));
    assert!(p.contains(SurfaceParms::WOODSTEPS));
    assert!(p.contains(SurfaceParms::NONSOLID));
    assert!(p.contains(SurfaceParms::RUBBLESTEPS));
    assert!(p.contains(SurfaceParms::SLIME));
    assert!(terrain.no_picmip);

    let disc = &shaders[2];
    assert_eq!(disc.stages[0].blend_func, Some(BlendFunc::BLEND));
    assert_eq!(disc.stages[0].rgb_gen, RgbGen::LightingDiffuse);

    let flagpole = &shaders[3];
    assert_eq!(flagpole.stages[0].rgb_gen, RgbGen::Environment);

    let barricade = &shaders[4];
    assert_eq!(
        barricade.stages[0].map,
        Some(MapSource::Map("quotidian/gfx/barricade.tga".to_owned()))
    );
    assert_eq!(barricade.stages[0].blend_func, Some(BlendFunc::BLEND));
    // ET: `rgbGen vertex` implies `alphaGen vertex` when no alphaGen was declared before it.
    assert_eq!(barricade.stages[0].rgb_gen, RgbGen::Vertex);
    assert_eq!(barricade.stages[0].alpha_gen, AlphaGen::Vertex);

    let seamine = &shaders[5];
    assert_eq!(seamine.stages.len(), 2);
    // Explicit alphaGen declared after rgbGen vertex wins.
    assert_eq!(seamine.stages[0].alpha_gen, AlphaGen::Const(0.5));
    // Explicit (non-identity) alphaGen declared before rgbGen vertex is preserved.
    assert_eq!(seamine.stages[1].alpha_gen, AlphaGen::Const(0.25));
    assert_eq!(
        seamine.stages[1].map,
        Some(MapSource::Map("models/lighthouse/minemetal.tga".to_owned()))
    );
}

#[test]
fn legacy_renderer2_light_directives_parse_without_warnings() {
    // Verbatim from the ET:Legacy mod pak `scripts/legacy_r2_light.shader`.
    let script = r"
        lights/defaultDynamicLight
        {
            {
                stage attenuationMapZ
                map lights/squarelight1a
                edgeClamp
            }
            {
                stage attenuationMapXY
                forceHighQuality
                map lights/round
                colored
                zeroClamp
            }
        }
        lights/defaultPointLight
        {
            lightFalloffImage	lights/squarelight1a
            {
                stage attenuationMapXY
                forceHighQuality
                map lights/squarelight1
                colored
                zeroClamp
            }
        }
    ";
    let mut warned = HashSet::new();
    let defs = parse_shader_script_with_warnings(script, &mut warned);
    assert!(warned.is_empty(), "unexpected warnings: {warned:?}");
    assert_eq!(defs.len(), 2);
    assert_eq!(defs[0].stages.len(), 2);
    assert_eq!(
        defs[0].stages[1].map,
        Some(MapSource::Map("lights/round".to_owned()))
    );
    assert_eq!(defs[0].stages[1].rgb_gen, RgbGen::Entity);
    assert_eq!(defs[0].stages[1].alpha_gen, AlphaGen::Entity);
    assert_eq!(defs[1].stages.len(), 1);
}

#[test]
fn unknown_tokens_still_warn_once() {
    let mut warned = HashSet::new();
    let _ = parse_shader_script_with_warnings(
        "textures/x/y\n{\n surfaceparm bogus\n {\n notAPath foo\n }\n}\n",
        &mut warned,
    );
    assert!(warned.contains("surfaceparm:bogus"));
    assert!(warned.contains("stage:notapath"));
}

#[test]
fn q3map_baseshader_inheritance_fills_missing_properties() {
    let mut lib = ShaderLibrary::new();
    // Derived shaders may be loaded before their base (scripts are unordered).
    lib.add_script(
        r#"
        textures/terrain/lm_0to1
        {
            q3map_baseshader textures/terrain/lm_base
            surfaceparm gravelsteps
            {
                map textures/terrain/sand.tga
            }
            {
                map textures/terrain/grass.tga
                alphaGen vertex
                blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
            }
        }
        textures/terrain/lm_stageless
        {
            q3map_baseshader textures/terrain/lm_base
        }
        textures/terrain/lm_cycle_a
        {
            q3map_baseshader textures/terrain/lm_cycle_b
        }
        textures/terrain/lm_cycle_b
        {
            q3map_baseshader textures/terrain/lm_cycle_a
        }
        textures/terrain/lm_missing_base
        {
            q3map_baseshader textures/terrain/does_not_exist
        }
        "#,
    );
    lib.add_script(
        r#"
        textures/terrain/lm_root
        {
            qer_editorimage textures/terrain/root_ed.tga
            surfaceparm landmine
            surfaceparm nomarks
            nopicmip
        }
        textures/terrain/lm_base
        {
            q3map_baseshader textures/terrain/lm_root
            surfaceparm snowsteps
            cull none
            {
                map textures/terrain/base.tga
            }
            {
                map $lightmap
                blendFunc filter
            }
        }
        "#,
    );

    let derived = lib.get("textures/terrain/lm_0to1").expect("derived");
    // Own stages preserved, flags unioned along the whole chain.
    assert_eq!(derived.stages.len(), 2);
    assert_eq!(derived.stages[1].alpha_gen, AlphaGen::Vertex);
    assert!(derived.surface_parms.contains(SurfaceParms::GRAVELSTEPS));
    assert!(derived.surface_parms.contains(SurfaceParms::SNOWSTEPS));
    assert!(derived.surface_parms.contains(SurfaceParms::NOMARKS));
    assert_eq!(derived.cull, CullMode::Front);
    assert!(derived.no_picmip);
    assert_eq!(
        derived.editor_image.as_deref(),
        Some("textures/terrain/root_ed.tga")
    );

    // A stageless derived shader inherits the base's stages (and cull) wholesale.
    let stageless = lib.get("textures/terrain/lm_stageless").expect("stageless");
    assert_eq!(stageless.stages.len(), 2);
    assert_eq!(stageless.stages[1].map, Some(MapSource::Lightmap));
    assert_eq!(stageless.cull, CullMode::None);
    assert!(stageless.expects_lightmap());

    // Cycles and missing bases degrade gracefully.
    assert!(
        lib.get("textures/terrain/lm_cycle_a")
            .expect("a")
            .stages
            .is_empty()
    );
    assert!(lib.get("textures/terrain/lm_missing_base").is_some());

    // Re-resolving is idempotent.
    let before = lib.get("textures/terrain/lm_0to1").cloned();
    lib.resolve_base_shaders();
    assert_eq!(lib.get("textures/terrain/lm_0to1").cloned(), before);
}

#[test]
fn parses_fogvars_waterfogvars_and_distance_cull() {
    let script = r#"
        textures/liquids/water_murky
        {
            waterfogvars ( 0.11 0.13 0.15 ) 0.2
            surfaceparm water
        }
        textures/liquids/pool
        {
            waterfogvars ( 0.1 0.1 0.1 ) 300
        }
        textures/skies/hazy
        {
            fogvars ( 0.5 0.6 0.7 ) 8000
            surfaceparm sky
        }
        models/foliage/grassfoliage1
        {
            nopicmip
            distanceCull 512 1792 0.49
            {
                map models/foliage/grassfoliage1.tga
                alphaFunc GE128
                rgbGen exactVertex
                alphaGen vertex
            }
        }
        models/foliage/broken
        {
            distanceCull 512 256 0.5
        }
    "#;
    let mut warned = HashSet::new();
    let defs = parse_shader_script_with_warnings(script, &mut warned);
    assert!(warned.is_empty(), "unexpected warnings: {warned:?}");
    assert_eq!(defs.len(), 5);

    let murky = defs[0].water_fog_vars.expect("waterfogvars");
    assert!(approx_eq(murky.color.y, 0.13, 1e-6));
    assert_eq!(murky.exp_density(), Some(0.2));
    assert_eq!(murky.linear_far(), None);

    let pool = defs[1].water_fog_vars.expect("waterfogvars");
    assert_eq!(pool.linear_far(), Some(300.0));

    let hazy = defs[2].fog_vars.expect("fogvars");
    assert!(hazy.is_linear());
    assert_eq!(hazy.color, Vec3::new(0.5, 0.6, 0.7));

    let cull = defs[3].distance_cull.expect("distanceCull");
    assert_eq!(
        (cull.inner, cull.outer, cull.alpha_threshold),
        (512.0, 1792.0, 0.49)
    );
    assert!(cull.is_visible_at(0.0));
    assert!(cull.is_visible_at(1000.0));
    assert!(!cull.is_visible_at(1500.0));
    assert!(approx_eq(cull.alpha_at(512.0), 1.0, 1e-6));
    assert!(defs[3].no_picmip);

    // ET disables a distanceCull whose outer radius does not exceed the inner one.
    assert!(defs[4].distance_cull.is_none());
}

#[test]
fn parses_videomap_stages_cleanly() {
    let script = r#"
        textures/sfx/monitor_screen
        {
            qer_editorimage textures/sfx/monitor_ed.tga
            {
                videoMap video/etintro.roq
                rgbGen identity
            }
            {
                map textures/sfx/scanlines.tga
                blendFunc add
            }
        }
        ui/assets/cinematic_preview
        {
            {
                VIDEOMAP \video\intro.roq
                blendFunc blend
            }
        }
    "#;
    let mut warned = HashSet::new();
    let defs = parse_shader_script_with_warnings(script, &mut warned);
    assert!(warned.is_empty(), "unexpected warnings: {warned:?}");
    assert_eq!(defs.len(), 2);

    let monitor = &defs[0];
    assert_eq!(monitor.stages.len(), 2);
    assert_eq!(
        monitor.stages[0].map,
        Some(MapSource::VideoMap("video/etintro.roq".to_owned()))
    );
    assert_eq!(monitor.first_video_map(), Some("video/etintro.roq"));
    assert_eq!(
        monitor.stages[0]
            .map
            .as_ref()
            .and_then(MapSource::video_map),
        Some("video/etintro.roq")
    );
    // `videoMap` is not a static image path, so `primary_texture` returns None
    // while `primary_diffuse_texture` falls back to stage 1 / editor image.
    assert_eq!(
        monitor.stages[0]
            .map
            .as_ref()
            .and_then(MapSource::primary_texture),
        None
    );

    let preview = &defs[1];
    assert_eq!(preview.stages.len(), 1);
    assert_eq!(
        preview.stages[0].map,
        Some(MapSource::VideoMap("video/intro.roq".to_owned()))
    );
    assert_eq!(preview.first_video_map(), Some("video/intro.roq"));
}

#[test]
fn deform_text_parses_all_eight_slots_without_warnings() {
    let script = r"
        textures/test/sign
        {
            deformVertexes text0
            deformVertexes text7
            deformVertexes TEXT3
            deformVertexes text9
            { map textures/test/sign.tga }
        }
    ";
    let mut warned = HashSet::new();
    let shaders = parse_shader_script_with_warnings(script, &mut warned);
    assert!(warned.is_empty(), "unexpected warnings: {warned:?}");
    assert_eq!(
        shaders[0].deform_vertexes,
        vec![
            DeformVertexes::Text(0),
            DeformVertexes::Text(7),
            DeformVertexes::Text(3),
            // ET:Legacy maps an out-of-range digit to `text0`.
            DeformVertexes::Text(0),
        ]
    );
    assert!(crate::eval::deform_hides_surface(
        &shaders[0].deform_vertexes
    ));
}

#[test]
fn normalzfade_defaults_match_et_legacy_bounds() {
    let shaders = parse_shader_script(
        r"
        fx/a
        {
            {
                map fx/a.tga
                alphaGen normalzfade 0.5
            }
        }
        fx/b
        {
            {
                map fx/b.tga
                alphaGen normalzfade 1.0 -0.2 0.8
            }
        }
    ",
    );
    assert_eq!(
        shaders[0].stages[0].alpha_gen,
        AlphaGen::NormalZFade {
            alpha: 0.5,
            threshold: -1.0,
            range: 1.0
        }
    );
    assert_eq!(
        shaders[1].stages[0].alpha_gen,
        AlphaGen::NormalZFade {
            alpha: 1.0,
            threshold: -0.2,
            range: 0.8
        }
    );
}

#[test]
fn opaque_shader_named_water_or_glass_is_not_classified_translucent() {
    let shaders = parse_shader_script(
        r"
        textures/test/water_tower_wall
        {
            { map textures/test/water_tower_wall.tga }
            {
                map $lightmap
                blendFunc filter
            }
        }
        textures/test/glass_bottle_label
        {
            { map textures/test/label.tga }
        }
        textures/test/water_blend
        {
            {
                map textures/test/water.tga
                blendFunc blend
            }
        }
        textures/test/stained_glass
        {
            surfaceparm trans
            { map textures/test/stained.tga }
        }
    ",
    );
    assert!(!shaders[0].pbr_hint.is_water);
    assert!(!shaders[1].pbr_hint.is_glass);
    assert!(shaders[2].pbr_hint.is_water);
    assert!(shaders[3].pbr_hint.is_glass);
}

#[test]
fn painted_vehicles_and_opaque_envmap_windows_are_not_chrome_or_translucent_glass() {
    let shaders = parse_shader_script(
        r"
        models/mapobjects/tanks_sd/churchill_flat
        {
            {
                map textures/effects/envmap_ice2.tga
                rgbGen lightingdiffuse
                tcGen environment
            }
            {
                map models/mapobjects/tanks_sd/churchill_flat.tga
                blendFunc GL_ONE GL_ONE_MINUS_SRC_ALPHA
                rgbGen lightingdiffuse
            }
        }
        models/mapobjects/tanks_sd/jagdpanther_full
        {
            {
                map models/mapobjects/tanks_sd/jagdpanther_full.tga
                rgbGen lightingDiffuse
            }
        }
        models/mapobjects/blitz_sd/blitz_sd_windows
        {
            {
                map textures/effects/envmap_slate.tga
                rgbGen lightingdiffuse
                tcGen environment
            }
            {
                map models/mapobjects/blitz_sd/blitz_sd.tga
                blendFunc GL_ONE GL_ONE_MINUS_SRC_ALPHA
                rgbgen lightingDiffuse
            }
        }
        ",
    );
    let churchill = shaders[0].pbr_hint;
    let jagdpanther = shaders[1].pbr_hint;
    let blitz_windows = shaders[2].pbr_hint;

    assert_eq!(churchill.metallic, 0.0);
    assert!(churchill.roughness >= 0.55);
    assert!(!churchill.is_glass);

    assert_eq!(jagdpanther.metallic, 0.0);
    assert!(jagdpanther.roughness >= 0.70);
    assert!(!jagdpanther.is_glass);

    assert!(!blitz_windows.is_glass);
    assert_eq!(blitz_windows.metallic, 0.0);
    assert!(blitz_windows.roughness >= 0.55);
}

#[test]
fn stock_weapon_envmap_shaders_are_painted_armor_not_bare_metal() {
    let shaders = parse_shader_script(
        r"
        models/weapons2/mp40/gun11
        {
            {
                map textures/effects/envmap_slate.tga
                rgbGen lightingdiffuse
                tcGen environment
            }
            {
                map models/weapons2/mp40/gun11_yd.tga
                blendFunc GL_ONE GL_ONE_MINUS_SRC_ALPHA
                rgbGen lightingdiffuse
            }
        }
        models/weapons2/thompson/thompson_la
        {
            {
                map textures/effects/envmap_slate.tga
                rgbGen lightingdiffuse
                tcGen environment
            }
            {
                map models/weapons2/thompson/thompson_la_yd.tga
                blendFunc GL_ONE GL_ONE_MINUS_SRC_ALPHA
                rgbGen lightingdiffuse
            }
        }
        models/weapons2/mp40/v_mp40_barrel
        {
            {
                map models/weapons2/mp40/gun11_yd.tga
                rgbGen lightingdiffuse
            }
        }
        ",
    );
    for shader in &shaders {
        let hint = shader.pbr_hint;
        assert_eq!(
            hint.material_class,
            MaterialClass::PaintedArmor,
            "{} should classify as PaintedArmor, not BareMetal",
            shader.name
        );
        assert_eq!(hint.metallic, 0.0, "{} must stay dielectric", shader.name);
        assert!(
            hint.roughness >= 0.55,
            "{} roughness {} too glossy for dark weapon texture",
            shader.name,
            hint.roughness
        );
    }
}

#[test]
fn shader_scripts_resolve_name_collisions_like_find_shader_in_shader_text() {
    // Search order (highest priority first): a custom map pk3 sorting *below* pak0.pk3 lists
    // its scripts after pak0's, so ET concatenates them first and its definition wins.
    let z_stock = r"
        textures/test/crate { { map textures/test/stock.tga } }
        textures/test/only_stock { { map textures/test/only.tga } }
    ";
    let a_override = r"
        textures/test/crate { { map textures/test/override.tga } }
        textures/test/crate { { map textures/test/second_block.tga } }
    ";
    let lib = ShaderLibrary::from_scripts_in_search_order([z_stock, a_override]);
    let crate_def = lib.get("textures/test/crate").expect("crate");
    assert_eq!(
        crate_def.stages[0].map,
        Some(MapSource::Map("textures/test/override.tga".into())),
        "the script listed last (lowest search priority) is first in the shader text",
    );
    assert!(lib.get("textures/test/only_stock").is_some());

    // A higher-priority (earlier listed) script loses the collision, regardless of its name.
    let lib = ShaderLibrary::from_scripts_in_search_order([a_override, z_stock]);
    assert_eq!(
        lib.get("textures/test/crate").expect("crate").stages[0].map,
        Some(MapSource::Map("textures/test/stock.tga".into())),
    );

    // Duplicate blocks inside one script keep the first definition.
    let lib = ShaderLibrary::from_scripts_in_search_order([a_override]);
    assert_eq!(
        lib.get("textures/test/crate").expect("crate").stages[0].map,
        Some(MapSource::Map("textures/test/override.tga".into())),
    );
    let mut dynamic = ShaderLibrary::new();
    dynamic.add_script(a_override);
    assert_eq!(
        dynamic.get("textures/test/crate").expect("crate").stages[0].map,
        Some(MapSource::Map("textures/test/override.tga".into())),
    );
}

#[test]
fn pre_mask_and_envmap_additive_stages_are_not_emissive_while_lamps_and_lava_stay_emissive() {
    let shaders = parse_shader_script(
        r"
        textures/radar/road_bigpuddle
        {
            surfaceparm trans
            surfaceparm splash
            {
                map textures/effects/envmap_radar.tga
                rgbGen identity
                tcGen environment
            }
            {
                map textures/liquids_sd/puddle_specular.tga
                rgbGen identity
                blendFunc GL_SRC_ALPHA GL_ONE
                tcGen environment
            }
            {
                map textures/temperate_sd/road_bigpuddle.tga
                blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
                rgbGen identity
            }
            {
                map $lightmap
                blendFunc GL_DST_COLOR GL_ZERO
                rgbGen identity
            }
        }
        textures/radar/metal_wet1
        {
            qer_editorimage textures/metals_sd/metal_ref1.tga
            {
                map textures/effects/envmap_radar.tga
                tcGen environment
            }
            {
                map textures/liquids_sd/puddle_specular.tga
                blendFunc GL_SRC_ALPHA GL_ONE
                tcGen environment
            }
            {
                map textures/metals_sd/metal_ref1.tga
                blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
            }
            {
                map $lightmap
                blendFunc GL_DST_COLOR GL_ZERO
            }
        }
        textures/custom/pre_mask_non_env_spec
        {
            {
                map textures/custom/base.tga
            }
            {
                map textures/custom/spec.tga
                blendFunc GL_SRC_ALPHA GL_ONE
            }
            {
                map textures/custom/mask.tga
                blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
            }
            {
                map $lightmap
                blendFunc GL_DST_COLOR GL_ZERO
            }
        }
        models/multiplayer/gold/gold
        {
            {
                map models/multiplayer/gold/gold.tga
            }
            {
                map textures/effects/envmap_gold.tga
                blendFunc GL_ONE GL_ONE
                tcGen environment
            }
        }
        textures/lights/light_c01
        {
            q3map_surfacelight 2000
            {
                map textures/lights/light_c01.tga
            }
            {
                map $lightmap
                blendFunc filter
            }
            {
                map textures/lights/light_c01.blend.tga
                blendFunc add
            }
        }
        textures/sfx/torch_flame
        {
            {
                map textures/sfx/flame1.tga
                blendFunc add
            }
        }
        textures/liquids/molten_lava
        {
            surfaceparm lava
            {
                map textures/liquids/lava.tga
            }
        }
        textures/custom/post_light_glow_panel
        {
            {
                map textures/custom/panel.tga
            }
            {
                map $lightmap
                blendFunc filter
            }
            {
                map textures/custom/panel_glow.tga
                blendFunc GL_SRC_ALPHA GL_ONE
            }
        }
        ",
    );
    assert_eq!(shaders.len(), 8);

    // Non-emissive pre-mask / envmap specular shaders (#2).
    assert!(!shaders[0].pbr_hint.is_emissive, "road_bigpuddle");
    assert!(!shaders[0].pbr_hint.is_water, "road_bigpuddle");
    assert_eq!(shaders[0].pbr_hint.metallic, 0.0);

    assert!(!shaders[1].pbr_hint.is_emissive, "metal_wet1");
    assert_eq!(shaders[1].pbr_hint.material_class, MaterialClass::BareMetal);

    assert!(!shaders[2].pbr_hint.is_emissive, "pre_mask_non_env_spec");

    assert!(!shaders[3].pbr_hint.is_emissive, "gold envmap specular");
    assert_eq!(shaders[3].pbr_hint.material_class, MaterialClass::Chrome);

    // Genuine emissives remain emissive.
    assert!(shaders[4].pbr_hint.is_emissive, "light_c01");
    assert!(shaders[5].pbr_hint.is_emissive, "torch_flame");
    assert!(shaders[6].pbr_hint.is_emissive, "molten_lava");
    assert_eq!(shaders[6].pbr_hint.material_class, MaterialClass::Lava);
    assert!(shaders[7].pbr_hint.is_emissive, "post_light_glow_panel");
}

#[test]
fn path_token_matching_and_surfaceparms_prevent_railgun_and_folder_false_metal() {
    let mut lib = ShaderLibrary::new();
    lib.add_script(
        r"
        textures/mp_railgun/lmterrain_base
        {
            surfaceparm landmine
            surfaceparm snowsteps
        }
        textures/mp_railgun/lmterrain_0
        {
            q3map_baseshader textures/mp_railgun/lmterrain_base
            { map textures/snow_sd/s_dirt_m03i_2_big.tga }
            { map $lightmap blendFunc filter }
        }
        textures/mp_railgun/lmterrain_1_standalone
        {
            { map textures/snow_sd/bigrock_rounded_faint.tga }
            { map $lightmap blendFunc filter }
        }
        textures/mp_railgun/lmterrain_2_standalone
        {
            { map textures/snow_sd/snow_m01.tga }
            { map $lightmap blendFunc filter }
        }
        textures/mp_railgun/lmterrain_bare
        {
            { map $lightmap blendFunc filter }
        }
        textures/fueldump/snow_floor
        {
            surfaceparm gravelsteps
            { map $lightmap }
            { map textures/snow/s_dirt_m03i_2.tga blendFunc filter }
        }
        textures/fueldump/door_m01asml
        {
            surfaceparm metalsteps
            { map textures/fueldump_sd/door_m01asml.tga }
        }
        textures/battery/rock_graynoise
        {
            { map $lightmap }
            { map textures/temperate_sd/rock_grayvar.tga blendFunc filter }
        }
        textures/battery/sand_disturb
        {
            surfaceparm gravelsteps
            { map textures/temperate_sd/sand_disturb_bright.tga }
        }
        textures/metal_misc/steel_beam_snow_override
        {
            surfaceparm snowsteps
            { map textures/metal_misc/ametal_m01.tga }
        }
        textures/wood/plank_metalsteps_override
        {
            surfaceparm metalsteps
            { map textures/wood/wood_m02.tga }
        }
        textures/props/rail_01
        {
            { map textures/props/rail_01.tga }
        }
        textures/props/metal_railing_02
        {
            { map textures/props/metal_railing_02.tga }
        }
        textures/props/guardrail_03
        {
            { map textures/props/guardrail_03.tga }
        }
        textures/bunker_sd/girder02
        {
            { map textures/bunker_sd/girder02.tga }
        }
        textures/props/steel_pipe_04
        {
            { map textures/props/steel_pipe_04.tga }
        }
        ",
    );

    // Railgun terrain must NEVER classify as metal (#3).
    let rg0 = lib.get("textures/mp_railgun/lmterrain_0").unwrap().pbr_hint;
    assert_eq!(rg0.material_class, MaterialClass::Snow);
    assert_eq!(rg0.metallic, 0.0);
    assert!(rg0.roughness >= 0.78);

    let rg1 = lib
        .get("textures/mp_railgun/lmterrain_1_standalone")
        .unwrap()
        .pbr_hint;
    assert_eq!(rg1.material_class, MaterialClass::RoughStone);
    assert_eq!(rg1.metallic, 0.0);
    assert!(rg1.roughness >= 0.80);

    let rg2 = lib
        .get("textures/mp_railgun/lmterrain_2_standalone")
        .unwrap()
        .pbr_hint;
    assert_eq!(rg2.material_class, MaterialClass::Snow);
    assert_eq!(rg2.metallic, 0.0);

    let rg_bare = lib
        .get("textures/mp_railgun/lmterrain_bare")
        .unwrap()
        .pbr_hint;
    assert_eq!(rg_bare.material_class, MaterialClass::DirtSand);
    assert_eq!(rg_bare.metallic, 0.0);

    // Fueldump & Battery shaders.
    let fd_snow = lib.get("textures/fueldump/snow_floor").unwrap().pbr_hint;
    assert_eq!(fd_snow.material_class, MaterialClass::DirtSand);
    assert_eq!(fd_snow.metallic, 0.0);

    let fd_door = lib.get("textures/fueldump/door_m01asml").unwrap().pbr_hint;
    assert_eq!(fd_door.material_class, MaterialClass::BareMetal);
    assert!(fd_door.metallic >= 0.75);

    let bat_rock = lib.get("textures/battery/rock_graynoise").unwrap().pbr_hint;
    assert_eq!(bat_rock.material_class, MaterialClass::RoughStone);
    assert_eq!(bat_rock.metallic, 0.0);

    let bat_sand = lib.get("textures/battery/sand_disturb").unwrap().pbr_hint;
    assert_eq!(bat_sand.material_class, MaterialClass::DirtSand);
    assert_eq!(bat_sand.metallic, 0.0);

    // Explicit SurfaceParms always beat path/filename substrings.
    let snow_over_metal = lib
        .get("textures/metal_misc/steel_beam_snow_override")
        .unwrap()
        .pbr_hint;
    assert_eq!(snow_over_metal.material_class, MaterialClass::Snow);
    assert_eq!(snow_over_metal.metallic, 0.0);

    let metal_over_wood = lib
        .get("textures/wood/plank_metalsteps_override")
        .unwrap()
        .pbr_hint;
    assert_eq!(metal_over_wood.material_class, MaterialClass::BareMetal);
    assert!(metal_over_wood.metallic >= 0.75);

    // Genuine rails, railings, guardrails, girders, and pipes stay metallic.
    for name in [
        "textures/props/rail_01",
        "textures/props/metal_railing_02",
        "textures/props/guardrail_03",
        "textures/bunker_sd/girder02",
        "textures/props/steel_pipe_04",
    ] {
        let hint = lib.get(name).unwrap().pbr_hint;
        assert_eq!(
            hint.material_class,
            MaterialClass::BareMetal,
            "{name} should be BareMetal"
        );
        assert!(hint.metallic >= 0.75, "{name} should be metallic");
    }
}

#[test]
fn curated_stock_material_classes_and_community_fallbacks_separate_physical_families() {
    let cases = [
        ("textures/metals_sd/detail_b", MaterialClass::BareMetal),
        ("textures/props/brass_trim", MaterialClass::Chrome),
        (
            "models/mapobjects/tanks_sd/churchill_flat",
            MaterialClass::PaintedArmor,
        ),
        (
            "textures/bunker_sd/int_wall01",
            MaterialClass::WeatheredConcrete,
        ),
        (
            "textures/egypt_walls_sd/bankwall01",
            MaterialClass::RoughStone,
        ),
        ("textures/radar/wall_c01_wet", MaterialClass::WetStone),
        ("textures/castle_wood/cwood_c10", MaterialClass::DryWood),
        ("textures/snow_sd/snow_var01_big", MaterialClass::Snow),
        ("textures/snow_sd/icelake2", MaterialClass::Ice),
        (
            "textures/desert_sd/sand_dirt_medium",
            MaterialClass::DirtSand,
        ),
        ("models/foliage/grassfoliage1", MaterialClass::GrassFoliage),
        ("textures/egypt_props_sd/siwa_carpet1", MaterialClass::Cloth),
        // Community map textures without hand-authored sidecars.
        (
            "textures/etl_frostbite/wet_cobble_01",
            MaterialClass::WetStone,
        ),
        ("textures/caen/rough_brick_wall", MaterialClass::RoughStone),
        ("textures/venice/wood_plank_03", MaterialClass::DryWood),
        (
            "textures/baserace/painted_armor_side",
            MaterialClass::PaintedArmor,
        ),
    ];

    for (path, expected) in cases {
        let def = ShaderLibrary::default_for_texture(path);
        assert_eq!(
            def.pbr_hint.material_class, expected,
            "{path} should classify as {expected:?}"
        );
        let (min_r, max_r) = expected.roughness_range();
        assert!(min_r < max_r, "{expected:?} roughness range invalid");
        assert!(
            def.pbr_hint.roughness >= min_r && def.pbr_hint.roughness <= max_r,
            "{path} base roughness {} outside {:?}",
            def.pbr_hint.roughness,
            (min_r, max_r)
        );
    }

    assert!(
        MaterialClass::RoughStone.normal_strength() > MaterialClass::PaintedArmor.normal_strength()
    );
    assert!(MaterialClass::PaintedArmor.normal_strength() > MaterialClass::Glass.normal_strength());
}
