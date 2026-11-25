use std::path::Path;

use glam::Vec3;

use crate::{
    AlphaFunc, AlphaGen, BlendFactor, BlendFunc, CullMode, DeformVertexes, DepthFunc, FogParms,
    MapSource, PbrSurfaceHint, RgbGen, ShaderLibrary, SkyParms, SortKey, SunLightDef, SurfaceParms,
    TcGen, TcMod, WaveForm, WaveFunc, normalize_shader_name, parse_shader_script,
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
}

#[test]
fn parses_all_pak0_shaders_when_local_etlegacy_present() {
    let pak0 = Path::new("/home/krazy/etlegacy/etmain/pak0.pk3");
    if !pak0.is_file() {
        return;
    }

    let cfg = etgold_vfs::VfsConfig::new("/home/krazy/etlegacy", "", "etmain");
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
}
