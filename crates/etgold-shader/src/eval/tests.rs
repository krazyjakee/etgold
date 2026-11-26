use super::*;
use crate::parse_shader_script;

fn approx(a: Vec4, b: Vec4) -> bool {
    (a - b).abs().max_element() < 1e-4
}

#[test]
fn blend_equations_match_gl_fixed_function() {
    let src = Vec4::new(0.5, 0.25, 1.0, 0.25);
    let dst = Vec4::new(0.2, 0.4, 0.6, 1.0);
    // add
    assert!(approx(
        apply_blend(Some(BlendFunc::ADD), src, dst),
        Vec4::new(0.7, 0.65, 1.0, 1.0)
    ));
    // filter (lightmap multiply)
    assert!(approx(
        apply_blend(Some(BlendFunc::FILTER), src, dst),
        src * dst
    ));
    // blend (alpha lerp)
    let lerp = src * 0.25 + dst * 0.75;
    assert!(approx(apply_blend(Some(BlendFunc::BLEND), src, dst), lerp));
    // detail 2x modulate (GL_DST_COLOR GL_SRC_COLOR)
    let detail = BlendFunc::new(BlendFactor::DstColor, BlendFactor::SrcColor);
    assert!(approx(
        apply_blend(Some(detail), Vec4::splat(0.5), dst),
        dst.clamp(Vec4::ZERO, Vec4::ONE)
    ));
    // no blendFunc replaces
    assert!(approx(apply_blend(None, src, dst), src));
    // GPU codes are unique
    let codes: std::collections::HashSet<u32> = [
        BlendFactor::Zero,
        BlendFactor::One,
        BlendFactor::SrcColor,
        BlendFactor::OneMinusSrcColor,
        BlendFactor::DstColor,
        BlendFactor::OneMinusDstColor,
        BlendFactor::SrcAlpha,
        BlendFactor::OneMinusSrcAlpha,
        BlendFactor::DstAlpha,
        BlendFactor::OneMinusDstAlpha,
        BlendFactor::SrcAlphaSaturate,
    ]
    .into_iter()
    .map(blend_factor_code)
    .collect();
    assert_eq!(codes.len(), 11);
}

#[test]
fn three_plus_stage_shader_composites_every_stage() {
    let shaders = parse_shader_script(
        r"
        textures/test/four_stage
        {
            {
                map textures/test/base.tga
            }
            {
                map textures/test/layer.tga
                blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA
                alphaGen vertex
            }
            {
                map $lightmap
                blendFunc GL_DST_COLOR GL_ZERO
            }
            {
                map textures/test/glow.tga
                blendFunc add
            }
        }
        ",
    );
    let shader = &shaders[0];
    let texels = [
        Vec4::new(0.8, 0.6, 0.4, 1.0),
        Vec4::new(0.2, 0.9, 0.2, 1.0),
        Vec4::new(0.5, 0.5, 0.5, 1.0),
        Vec4::new(0.1, 0.0, 0.0, 1.0),
    ];
    let vertex = Vec4::new(1.0, 1.0, 1.0, 0.5);
    let out = composite_stages(shader, &texels, vertex, 0.0);
    let mixed = texels[0] * 0.5 + texels[1] * 0.5;
    let expected = (mixed * texels[2] + texels[3]).truncate();
    assert!(
        (out.truncate() - expected).abs().max_element() < 1e-4,
        "{out:?}"
    );

    // Perturbing any single stage changes the final pixel.
    for i in 0..texels.len() {
        let mut t = texels;
        t[i] = Vec4::new(0.0, 0.3, 1.0, 1.0);
        let changed = composite_stages(shader, &t, vertex, 0.0);
        assert!(
            (changed - out).abs().max_element() > 1e-3,
            "stage {i} did not contribute"
        );
    }
}

#[test]
fn terrain_vertex_alpha_selects_layers() {
    let shaders = parse_shader_script(
        r"
        textures/mp_siwa/lmterrain_0to1
        {
            { map textures/a.tga
              rgbgen identity }
            { map textures/b.tga
              rgbgen identity
              alphaGen vertex
              blendFunc GL_SRC_ALPHA GL_ONE_MINUS_SRC_ALPHA }
            { map $lightmap
              blendFunc GL_DST_COLOR GL_ZERO }
            { map textures/detail.tga
              blendFunc GL_DST_COLOR GL_SRC_COLOR
              detail
              tcMod scale 6 6 }
        }
        ",
    );
    let a = Vec4::new(0.9, 0.8, 0.6, 1.0);
    let b = Vec4::new(0.3, 0.5, 0.2, 1.0);
    let lm = Vec4::splat(1.0);
    let neutral_detail = Vec4::splat(0.5);
    let texels = [a, b, lm, neutral_detail];
    let at0 = composite_stages(&shaders[0], &texels, Vec4::new(1.0, 1.0, 1.0, 0.0), 0.0);
    let at1 = composite_stages(&shaders[0], &texels, Vec4::new(1.0, 1.0, 1.0, 1.0), 0.0);
    assert!((at0.truncate() - a.truncate()).abs().max_element() < 1e-4);
    assert!((at1.truncate() - b.truncate()).abs().max_element() < 1e-4);
}

#[test]
fn rgb_and_alpha_gens_follow_et_semantics() {
    let v = Vec3::new(0.25, 0.5, 0.75);
    assert_eq!(evaluate_rgb_gen(&RgbGen::Identity, v, 3.0), Vec3::ONE);
    assert_eq!(evaluate_rgb_gen(&RgbGen::Environment, v, 3.0), Vec3::ONE);
    assert_eq!(evaluate_rgb_gen(&RgbGen::Vertex, v, 0.0), v);
    assert_eq!(evaluate_rgb_gen(&RgbGen::ExactVertex, v, 0.0), v);
    assert_eq!(
        evaluate_rgb_gen(&RgbGen::OneMinusVertex, v, 0.0),
        Vec3::ONE - v
    );
    let wave = WaveForm {
        func: WaveFunc::Sawtooth,
        base: 0.0,
        amplitude: 2.0,
        phase: 0.0,
        freq: 1.0,
    };
    // Clamped to [0, 1] like RB_CalcWaveColor.
    assert_eq!(evaluate_rgb_gen(&RgbGen::Wave(wave), v, 0.75), Vec3::ONE);
    assert!((evaluate_rgb_gen(&RgbGen::Wave(wave), v, 0.25).x - 0.5).abs() < 1e-5);
    assert_eq!(evaluate_alpha_gen(&AlphaGen::Vertex, 0.3, 0.0), 0.3);
    assert!((evaluate_alpha_gen(&AlphaGen::OneMinusVertex, 0.3, 0.0) - 0.7).abs() < 1e-6);
    assert_eq!(evaluate_alpha_gen(&AlphaGen::Const(2.0), 0.3, 0.0), 1.0);
    assert_eq!(evaluate_alpha_gen(&AlphaGen::Identity, 0.3, 0.0), 1.0);
}

#[test]
fn anim_map_cycles_at_declared_frequency() {
    // `animMap 10 f1 .. f8` (textures/sfx/wilsflame1): 10 frames per second.
    assert_eq!(anim_map_frame(0.0, 10.0, 8), 0);
    assert_eq!(anim_map_frame(0.099, 10.0, 8), 0);
    assert_eq!(anim_map_frame(0.1, 10.0, 8), 1);
    assert_eq!(anim_map_frame(0.75, 10.0, 8), 7);
    assert_eq!(anim_map_frame(0.8, 10.0, 8), 0);
    assert_eq!(anim_map_frame(1.25, 10.0, 8), 4);
    // One full cycle takes frame_count / frequency seconds.
    let frames: Vec<usize> = (0..16)
        .map(|i| anim_map_frame(i as f32 * 0.1 + 0.05, 10.0, 8))
        .collect();
    assert_eq!(frames, vec![0, 1, 2, 3, 4, 5, 6, 7, 0, 1, 2, 3, 4, 5, 6, 7]);
    // Degenerate inputs never panic.
    assert_eq!(anim_map_frame(5.0, 10.0, 0), 0);
    assert_eq!(anim_map_frame(5.0, 10.0, 1), 0);
    assert_eq!(anim_map_frame(-1.0, 10.0, 4), 0);
    assert_eq!(anim_map_frame(f32::NAN, 10.0, 4), 0);
    assert!(anim_map_frame(1e30, 1e30, 4) < 4);
}

#[test]
fn environment_tex_coords_follow_view_reflection() {
    // Looking straight at a wall facing +X: reflection points back at the viewer -> center.
    let st = environment_tex_coord(Vec3::ZERO, Vec3::X, Vec3::new(100.0, 0.0, 0.0));
    assert!((st - Vec2::splat(0.5)).abs().max_element() < 1e-5);
    // Viewer offset along +Y moves s, along +Z moves t (opposite sign).
    let st_y = environment_tex_coord(Vec3::ZERO, Vec3::X, Vec3::new(100.0, 100.0, 0.0));
    assert!(st_y.x < 0.5 && (st_y.y - 0.5).abs() < 1e-5);
    let st_z = environment_tex_coord(Vec3::ZERO, Vec3::X, Vec3::new(100.0, 0.0, 100.0));
    assert!(st_z.y > 0.5 && (st_z.x - 0.5).abs() < 1e-5);
}

#[test]
fn positional_deforms_match_et_math() {
    let wave = WaveForm {
        func: WaveFunc::Sin,
        base: 0.0,
        amplitude: 3.0,
        phase: 0.0,
        freq: 0.0,
    };
    // freq == 0: uniform offset along the normal by the wave value at phase 0 (sin(0) = 0).
    let mut p = [Vec3::new(1.0, 2.0, 3.0)];
    apply_vertex_deforms(
        &[DeformVertexes::Wave { div: 30.0, wave }],
        &mut p,
        &[Vec3::Z],
        &[],
        1.0,
    );
    assert!((p[0] - Vec3::new(1.0, 2.0, 3.0)).length() < 1e-5);

    // Move: whole surface translated by offset * wave.
    let move_wave = WaveForm {
        func: WaveFunc::Square,
        base: 0.0,
        amplitude: 1.0,
        phase: 0.0,
        freq: 1.0,
    };
    let mut p = [Vec3::ZERO, Vec3::ONE];
    apply_vertex_deforms(
        &[DeformVertexes::Move {
            offset: Vec3::new(0.0, 0.0, 10.0),
            wave: move_wave,
        }],
        &mut p,
        &[],
        &[],
        0.25,
    );
    assert_eq!(p, [Vec3::new(0.0, 0.0, 10.0), Vec3::new(1.0, 1.0, 11.0)]);

    // Wave with spread: vertices at different positions get different phases.
    let spread_wave = WaveForm {
        func: WaveFunc::Sin,
        base: 0.0,
        amplitude: 2.0,
        phase: 0.0,
        freq: 0.5,
    };
    let mut p = [Vec3::ZERO, Vec3::new(7.5, 0.0, 0.0)];
    apply_vertex_deforms(
        &[DeformVertexes::Wave {
            div: 30.0,
            wave: spread_wave,
        }],
        &mut p,
        &[Vec3::Z, Vec3::Z],
        &[],
        0.0,
    );
    assert!(p[0].z.abs() < 1e-5);
    // phase offset = 7.5 / 30 = 0.25 -> sin(TAU * 0.25) = 1 -> +2 along normal.
    assert!((p[1].z - 2.0).abs() < 1e-4);

    // Bulge: sin(s * width + t * speed) * height along the normal.
    let mut p = [Vec3::ZERO];
    apply_vertex_deforms(
        &[DeformVertexes::Bulge {
            width: std::f32::consts::FRAC_PI_2,
            height: 4.0,
            speed: 0.0,
        }],
        &mut p,
        &[Vec3::X],
        &[Vec2::new(1.0, 0.0)],
        0.0,
    );
    assert!((p[0] - Vec3::new(4.0, 0.0, 0.0)).length() < 1e-4);
}

#[test]
fn autosprite_quads_face_the_camera() {
    // A 32x32 flag quad lying in the XZ plane.
    let corners = [
        Vec3::new(-16.0, 0.0, 16.0),
        Vec3::new(16.0, 0.0, 16.0),
        Vec3::new(16.0, 0.0, -16.0),
        Vec3::new(-16.0, 0.0, -16.0),
    ];
    // Camera looking along +X: left = +Y, up = +Z (ET axis[1], axis[2]).
    let left = Vec3::Y;
    let up = Vec3::Z;
    let forward = Vec3::X;
    let q = autosprite_quad(corners, left, up);
    let normal = (q[1] - q[0]).cross(q[3] - q[0]).normalize();
    assert!(
        normal.cross(forward).length() < 1e-4,
        "quad normal {normal:?} not parallel to view"
    );
    // Centroid preserved; half-extent = radius = |c0 - mid| * 0.707.
    let mid = (q[0] + q[1] + q[2] + q[3]) * 0.25;
    assert!(mid.length() < 1e-4);
    let r = (16.0_f32 * 16.0 * 2.0).sqrt() * 0.707;
    assert!((q[0] - (left + up) * r).length() < 1e-3);
    // Every corner lies in the view plane through the centroid.
    for c in q {
        assert!(c.dot(forward).abs() < 1e-4);
    }

    // Rotating the camera rotates the sprite with it.
    let left2 = Vec3::new(-1.0, 1.0, 0.0).normalize();
    let forward2 = Vec3::new(1.0, 1.0, 0.0).normalize();
    let q2 = autosprite_quad(corners, left2, up);
    let n2 = (q2[1] - q2[0]).cross(q2[3] - q2[0]).normalize();
    assert!(n2.cross(forward2).length() < 1e-4);
}

#[test]
fn autosprite2_pivots_around_long_axis() {
    // A tall 8x64 beam in the XZ plane (long axis = Z).
    let corners = [
        Vec3::new(-4.0, 0.0, 64.0),
        Vec3::new(4.0, 0.0, 64.0),
        Vec3::new(4.0, 0.0, 0.0),
        Vec3::new(-4.0, 0.0, 0.0),
    ];
    // Camera looking along +X: the beam must rotate to span Y instead of X.
    let q = autosprite2_quad(corners, Vec3::X);
    for c in q {
        assert!(c.x.abs() < 1e-4, "corner {c:?} not pivoted into view plane");
    }
    // Long axis endpoints preserved (z extents unchanged), width preserved.
    assert!((q[0].z - 64.0).abs() < 1e-4 && (q[3].z).abs() < 1e-4);
    assert!(((q[0] - q[1]).length() - 8.0).abs() < 1e-4);
    assert!(((q[2] - q[3]).length() - 8.0).abs() < 1e-4);
    // Not self-intersecting: both short edges oriented the same way.
    assert!((q[1] - q[0]).dot(q[2] - q[3]) > 0.0);
    // Degenerate view along the axis leaves geometry unchanged.
    assert_eq!(autosprite2_quad(corners, Vec3::Z), corners);
}

#[test]
fn deform_classification_helpers() {
    assert!(has_autosprite(&[DeformVertexes::AutoSprite2]));
    assert!(!has_autosprite(&[DeformVertexes::ProjectionShadow]));
    assert!(has_positional_deform(&[DeformVertexes::Bulge {
        width: 1.0,
        height: 1.0,
        speed: 1.0
    }]));
    assert!(!has_positional_deform(&[DeformVertexes::AutoSprite]));
}
