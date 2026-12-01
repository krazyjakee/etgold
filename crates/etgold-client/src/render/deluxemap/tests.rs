use etgold_bsp::{
    BspBrush, BspBrushSide, BspDrawVert, BspEntity, BspFace, BspHeader, BspLeaf, BspModel,
    BspPlane, BspShader, BspVisData, FaceType, LightGrid, LightGridCell, LumpDirEntry,
};
use etgold_physics::{CONTENTS_SOLID, SURF_SKY};
use etgold_shader::SunLightDef;

use crate::render::coords::et_to_bevy_normal;
use crate::render::lighting::LightmapTile;

use super::cache::*;
use super::synth::*;
use super::*;

/// Strength `k` of the zero-flat-shift normal-difference diffuse modulation
/// (mirrors `q3_enhanced.wgsl`).
const DELUXE_DIFFUSE_MOD_STRENGTH: f32 = 1.35;

/// Lower clamp of diffuse modulation (prevents mortar crevices from crushing to black).
const DELUXE_DIFFUSE_MOD_MIN: f32 = 0.45;

/// Upper clamp of diffuse modulation (prevents grazing bump spikes from clipping walls).
const DELUXE_DIFFUSE_MOD_MAX: f32 = 1.65;

/// Calibration scale of the baked-light GGX specular lobe (mirrors `q3_enhanced.wgsl`).
const DELUXE_SPEC_SCALE: f32 = 0.42;

/// Minimum GGX `alpha` for baked area/lightmap specular (prevents Dirac firefly spikes).
const DELUXE_SPEC_ALPHA_MIN: f32 = 0.04;

/// CPU mirror of `q3_deluxemap_diffuse_mod` in `q3_enhanced.wgsl` (Issue #9).
///
/// Equals `1.0` whenever `n_detail == n_geom` (zero flat-wall brightness shift) or
/// `directionality == 0.0`, while revealing crisp normal-map relief at grazing light angles.
fn deluxemap_diffuse_mod(
    n_geom: Vec3,
    n_detail: Vec3,
    light_dir: Vec3,
    directionality: f32,
) -> f32 {
    let ng = n_geom.normalize_or(Vec3::Y);
    let nd = n_detail.normalize_or(ng);
    let l = light_dir.normalize_or(ng);
    let d = directionality.clamp(0.0, 1.0);
    let ndotl_geom = ng.dot(l).max(0.0);
    let ndotl_detail = nd.dot(l).max(0.0);
    (1.0 + DELUXE_DIFFUSE_MOD_STRENGTH * d * (ndotl_detail - ndotl_geom))
        .clamp(DELUXE_DIFFUSE_MOD_MIN, DELUXE_DIFFUSE_MOD_MAX)
}

/// CPU mirror of `q3_deluxemap_ggx_specular` in `q3_enhanced.wgsl` (Issue #9).
///
/// Cook-Torrance GGX specular lobe driven by the directional fraction of baked lightmap
/// irradiance, keeping rough rock/sand (`roughness >= 0.85`) matte while giving metallic and
/// wet surfaces crisp baked-lamp highlights.
#[allow(clippy::too_many_arguments)]
fn deluxemap_ggx_specular(
    n_detail: Vec3,
    view_dir: Vec3,
    light_dir: Vec3,
    lightmap_irradiance: Vec3,
    directionality: f32,
    perceptual_roughness: f32,
    metallic: f32,
    base_color: Vec3,
    reflectance: Vec3,
) -> Vec3 {
    let d = directionality.clamp(0.0, 1.0);
    if d <= 1e-4 {
        return Vec3::ZERO;
    }
    let n = n_detail.normalize_or(Vec3::Y);
    let v = view_dir.normalize_or(n);
    let l = light_dir.normalize_or(n);
    let ndotl = n.dot(l).max(0.0);
    if ndotl <= 1e-4 {
        return Vec3::ZERO;
    }
    let ndotv = n.dot(v).max(1e-4);
    let h = (l + v).normalize_or(n);
    let ndoth = n.dot(h).max(0.0);
    let vdoth = v.dot(h).max(0.0);

    let rough = perceptual_roughness.clamp(0.089, 1.0);
    let alpha = (rough * rough).max(DELUXE_SPEC_ALPHA_MIN);
    let alpha2 = alpha * alpha;

    // Trowbridge-Reitz GGX NDF.
    let denom = ndoth * ndoth * (alpha2 - 1.0) + 1.0;
    let ndf = alpha2 / (std::f32::consts::PI * denom * denom).max(1e-6);

    // Height-correlated Smith-GGX visibility term.
    let ggx_v = ndotl * (ndotv * ndotv * (1.0 - alpha2) + alpha2).sqrt();
    let ggx_l = ndotv * (ndotl * ndotl * (1.0 - alpha2) + alpha2).sqrt();
    let vis = 0.5 / (ggx_v + ggx_l).max(1e-5);

    // Schlick Fresnel with Bevy's dielectric F0 = 0.16 * reflectance^2.
    let m = metallic.clamp(0.0, 1.0);
    let f0_dielectric = 0.16 * reflectance * reflectance;
    let f0 = f0_dielectric.lerp(base_color.max(Vec3::ZERO), m);
    let fresnel = f0 + (Vec3::ONE - f0) * (1.0 - vdoth).clamp(0.0, 1.0).powi(5);

    // Gently damp dielectric grazing sheen on very rough matte stone/sand (>= 0.80) while
    // preserving full GGX response on metals and wet/glossy surfaces.
    let rough_t = ((rough - 0.78) / (0.96 - 0.78)).clamp(0.0, 1.0);
    let smooth_rough = rough_t * rough_t * (3.0 - 2.0 * rough_t);
    let matte_damp = 1.0 - smooth_rough * 0.65 * (1.0 - m);

    let radiance =
        lightmap_irradiance.max(Vec3::ZERO) * (d * std::f32::consts::PI * DELUXE_SPEC_SCALE);
    let raw_spec = radiance * fresnel * (ndf * vis * ndotl * matte_damp);
    // Soft highlight cap prevents narrow grazing peaks from creating bloom fireflies.
    raw_spec.min(radiance * 2.5)
}

/// Builds a minimal valid `BspMap` with optional solid occluder brushes, a sky ceiling,
/// entities, and lightgrid cells for deterministic deluxemap unit tests.
fn make_test_bsp(
    brushes: Vec<(glam::Vec3, glam::Vec3, u32)>,
    entities: Vec<BspEntity>,
    light_grid: LightGrid,
    faces: Vec<BspFace>,
    draw_verts: Vec<BspDrawVert>,
    draw_indexes: Vec<i32>,
) -> BspMap {
    let shaders = vec![
        BspShader {
            name: "textures/test/stone".to_owned(),
            surface_flags: 0,
            content_flags: CONTENTS_SOLID as i32,
        },
        BspShader {
            name: "textures/test/sky".to_owned(),
            surface_flags: SURF_SKY as i32,
            content_flags: CONTENTS_SOLID as i32,
        },
    ];
    let mut planes = Vec::new();
    let mut bsp_brushes = Vec::new();
    let mut brush_sides = Vec::new();
    let mut leaf_brushes = Vec::new();

    for (b_idx, (mins, maxs, surf_flags)) in brushes.into_iter().enumerate() {
        let shader_idx = if (surf_flags & SURF_SKY) != 0 { 1 } else { 0 };
        let first_side = brush_sides.len() as i32;
        let side_planes = [
            (glam::Vec3::X, maxs.x),
            (glam::Vec3::NEG_X, -mins.x),
            (glam::Vec3::Y, maxs.y),
            (glam::Vec3::NEG_Y, -mins.y),
            (glam::Vec3::Z, maxs.z),
            (glam::Vec3::NEG_Z, -mins.z),
        ];
        for (normal, dist) in side_planes {
            let plane_num = planes.len() as i32;
            planes.push(BspPlane { normal, dist });
            brush_sides.push(BspBrushSide {
                plane_num,
                shader_num: shader_idx,
            });
        }
        bsp_brushes.push(BspBrush {
            first_side,
            num_sides: 6,
            shader_num: shader_idx,
        });
        leaf_brushes.push(b_idx as i32);
    }

    let num_faces = faces.len() as i32;
    let num_brushes = bsp_brushes.len() as i32;
    BspMap {
        header: BspHeader {
            magic: *b"IBSP",
            version: 47,
            lumps: [LumpDirEntry {
                offset: 0,
                length: 0,
            }; 17],
        },
        entities,
        shaders,
        planes,
        nodes: Vec::new(),
        leaves: vec![BspLeaf {
            cluster: 0,
            area: 0,
            mins: [-2048, -2048, -2048],
            maxs: [2048, 2048, 2048],
            first_leaf_face: 0,
            num_leaf_faces: num_faces,
            first_leaf_brush: 0,
            num_leaf_brushes: num_brushes,
        }],
        leaf_faces: (0..num_faces).collect(),
        leaf_brushes,
        models: vec![BspModel {
            mins: glam::Vec3::splat(-2048.0),
            maxs: glam::Vec3::splat(2048.0),
            first_face: 0,
            num_faces,
            first_brush: 0,
            num_brushes,
        }],
        brushes: bsp_brushes,
        brush_sides,
        draw_verts,
        draw_indexes,
        fogs: Vec::new(),
        faces,
        lightmaps: Vec::new(),
        light_grid,
        vis_data: BspVisData {
            num_vecs: 0,
            vec_size: 0,
            vecs: Vec::new(),
        },
    }
}

fn make_entity(pairs: &[(&str, &str)]) -> BspEntity {
    let mut properties = std::collections::HashMap::new();
    for &(k, v) in pairs {
        properties.insert(k.to_owned(), v.to_owned());
    }
    BspEntity { properties }
}

#[test]
fn encode_decode_deluxemap_texel_roundtrip() {
    let cases = [
        (Vec3::X, 1.0),
        (Vec3::Y, 0.0),
        (Vec3::NEG_Z, 0.5),
        (Vec3::new(0.6, 0.7, -0.387).normalize(), 0.82),
        (Vec3::new(-0.3, -0.4, 0.866).normalize(), 0.35),
    ];
    for (dir, d) in cases {
        let encoded = encode_deluxemap_texel(dir, d);
        let (dec_dir, dec_d) = decode_deluxemap_texel(encoded);
        assert!(
            dec_dir.dot(dir) > 0.999,
            "direction roundtrip drift for {dir:?}: got {dec_dir:?}"
        );
        assert!(
            (dec_d - d).abs() < 0.01,
            "directionality roundtrip drift for {d}: got {dec_d}"
        );
    }

    // Degenerate/NaN inputs fall back cleanly to +Y with clamped directionality.
    let bad = encode_deluxemap_texel(Vec3::ZERO, f32::NAN);
    assert_eq!(bad, neutral_deluxemap_texel());
    let (dec_dir, dec_d) = decode_deluxemap_texel(neutral_deluxemap_texel());
    assert!(dec_dir.dot(Vec3::Y) > 0.999);
    assert_eq!(dec_d, 0.0);
}

#[test]
fn sun_visibility_vs_shadowed_wall() {
    // Place a solid occluder roof above x in [-200, 200], y in [-200, 200], z in [120, 160].
    let bsp = make_test_bsp(
        vec![(
            glam::Vec3::new(-200.0, -200.0, 120.0),
            glam::Vec3::new(200.0, 200.0, 160.0),
            0,
        )],
        Vec::new(),
        LightGrid::empty(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let clip = ClipMap::from_bsp(&bsp);
    let sun = SunLightDef {
        color: glam::Vec3::ONE,
        intensity: 180.0,
        yaw_deg: 0.0,
        pitch_deg: 45.0,
        deviance: None,
        samples: None,
    };
    let expected_sun_bevy = et_to_bevy_normal(sun.sun_direction_zup());

    // Sunlit ground point outside the roof (x = 400): clear line of sight to sun.
    let (lit_dir, lit_d) = evaluate_surface_deluxemap_sample(
        glam::Vec3::new(400.0, 0.0, 0.0),
        glam::Vec3::Z,
        &bsp,
        &clip,
        Some(&sun),
        &[],
        &[],
    );
    assert!(
        lit_dir.dot(expected_sun_bevy) > 0.99,
        "sunlit floor should point toward sun: got {lit_dir:?}, expected {expected_sun_bevy:?}"
    );
    assert!(
        lit_d > 0.85,
        "sunlit floor should have strong directionality, got {lit_d}"
    );

    // Shadowed floor point directly under the solid roof (x = 0, y = 0, z = 0).
    let (_shad_dir, shad_d) = evaluate_surface_deluxemap_sample(
        glam::Vec3::new(0.0, 0.0, 0.0),
        glam::Vec3::Z,
        &bsp,
        &clip,
        Some(&sun),
        &[],
        &[],
    );
    assert!(
        shad_d < 0.05,
        "shadowed floor under roof without other lights must have ~0 directionality: {shad_d}"
    );
}

#[test]
fn point_light_dominance_and_occlusion() {
    // Solid dividing wall at x in [-10, 10], y in [-256, 256], z in [-64, 256].
    let lights_ents = vec![
        make_entity(&[
            ("classname", "light"),
            ("origin", "128 0 64"),
            ("light", "300"),
        ]),
        make_entity(&[
            ("classname", "light"),
            ("origin", "-128 0 64"),
            ("light", "600"),
        ]),
    ];
    let bsp = make_test_bsp(
        vec![(
            glam::Vec3::new(-10.0, -256.0, -64.0),
            glam::Vec3::new(10.0, 256.0, 256.0),
            0,
        )],
        lights_ents,
        LightGrid::empty(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let clip = ClipMap::from_bsp(&bsp);
    let lights = extract_deluxemap_point_lights(&bsp);
    assert_eq!(lights.len(), 2);

    // Floor point on the +X side (x = 64, y = 0, z = 0) can see light[0] at (128, 0, 64),
    // while the brighter light[1] at (-128, 0, 64) is occluded by the solid wall!
    let (dir_bevy, d) = evaluate_surface_deluxemap_sample(
        glam::Vec3::new(64.0, 0.0, 0.0),
        glam::Vec3::Z,
        &bsp,
        &clip,
        None,
        &lights,
        &[0, 1],
    );
    let expected_et =
        (glam::Vec3::new(128.0, 0.0, 64.0) - glam::Vec3::new(64.0, 0.0, 2.0)).normalize();
    let expected_bevy = et_to_bevy_normal(expected_et);
    assert!(
        dir_bevy.dot(expected_bevy) > 0.99,
        "visible +X lamp should dominate occluded -X lamp: {dir_bevy:?} vs {expected_bevy:?}"
    );
    assert!(
        d > 0.7,
        "nearby indoor lamp should produce strong directionality, got {d}"
    );
}

#[test]
fn lightgrid_fallback_populates_direction_when_no_explicit_lights() {
    // Lightgrid cell pointing along +X (lat = 64 -> sin=1, cos=0; lng = 0 -> cos=1, sin=0).
    let cell = LightGridCell {
        ambient: [40, 40, 40],
        directed: [200, 180, 160],
        lat_long: [64, 0],
    };
    let grid = LightGrid {
        origin: glam::Vec3::splat(-128.0),
        cell_size: glam::Vec3::splat(64.0),
        bounds: [4, 4, 4],
        cells: vec![cell; 64],
    };
    let bsp = make_test_bsp(
        Vec::new(),
        Vec::new(),
        grid,
        Vec::new(),
        Vec::new(),
        Vec::new(),
    );
    let clip = ClipMap::from_bsp(&bsp);

    // Wall facing +X at origin with no sun and no point lights: falls back to lightgrid +X.
    let (dir_bevy, d) = evaluate_surface_deluxemap_sample(
        glam::Vec3::ZERO,
        glam::Vec3::X,
        &bsp,
        &clip,
        None,
        &[],
        &[],
    );
    let expected_bevy = et_to_bevy_normal(glam::Vec3::X);
    assert!(
        dir_bevy.dot(expected_bevy) > 0.98,
        "expected lightgrid +X fallback, got {dir_bevy:?}"
    );
    assert!(
        d > 0.5,
        "strong directed lightgrid should yield noticeable directionality, got {d}"
    );
}

#[test]
fn dlm_cache_roundtrip_and_corrupt_rejection() {
    let pages = vec![DeluxemapPageData {
        width: 4,
        height: 4,
        pixels: (0..16)
            .flat_map(|i| {
                encode_deluxemap_texel(
                    Vec3::new(i as f32 * 0.1 - 0.8, 0.7, 0.2).normalize(),
                    (i as f32) / 15.0,
                )
            })
            .collect(),
    }];
    let hash = 0x1234_5678_9abc_def0_u64;
    let encoded = encode_dlm_bytes(hash, &pages);

    // Exact roundtrip.
    let decoded = decode_dlm_bytes(&encoded, Some(hash), 1).expect("valid decode");
    assert_eq!(decoded, pages);

    // Wrong hash rejected.
    assert!(decode_dlm_bytes(&encoded, Some(hash ^ 1), 1).is_none());
    // Wrong page count rejected.
    assert!(decode_dlm_bytes(&encoded, Some(hash), 2).is_none());
    // Truncated rejected.
    assert!(decode_dlm_bytes(&encoded[..encoded.len() - 1], Some(hash), 1).is_none());
    // Bit flip rejected by trailing SHA-256 checksum.
    let mut flipped = encoded.clone();
    flipped[30] ^= 0xFF;
    assert!(decode_dlm_bytes(&flipped, Some(hash), 1).is_none());
    // Bad magic rejected.
    let mut bad_magic = encoded.clone();
    bad_magic[0] = b'X';
    assert!(decode_dlm_bytes(&bad_magic, None, 1).is_none());

    // Disk cache roundtrip inside an isolated temp directory (never touches ~/.etgold).
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp_home = std::env::temp_dir().join(format!("etgold_deluxe_test_{unique}"));
    let saved =
        save_deluxemap_cache(&tmp_home, "maps/oasis.bsp", hash, &pages).expect("save cache");
    assert!(saved.is_file());
    let loaded = load_deluxemap_cache(&tmp_home, "maps/oasis.bsp", hash, 1).expect("load cache");
    assert_eq!(loaded, pages);

    // Sidecar PNG override test.
    let sidecar_dir = tmp_home.join(DELUXE_SIDECAR_SUBDIR);
    std::fs::create_dir_all(&sidecar_dir).expect("mkdir sidecar");
    let sidecar_png = sidecar_dir.join("oasis_deluxe.png");
    let img = image::RgbaImage::from_raw(4, 4, pages[0].pixels.clone()).expect("rgba");
    img.save(&sidecar_png).expect("save png sidecar");
    let from_sidecar =
        load_deluxemap_sidecar(&tmp_home, "maps/oasis.bsp", 1).expect("load png sidecar");
    assert_eq!(from_sidecar, pages);

    let _ = std::fs::remove_dir_all(&tmp_home);
}

#[test]
fn zero_flat_shift_and_ggx_metallic_vs_matte_stone() {
    let n_geom = Vec3::Y;
    let l_grazing = Vec3::new(0.9, 0.3, 0.0).normalize();
    // Flat normal (N_detail == N_geom) MUST produce exact 1.0 diffuse modulation.
    let flat_mod = deluxemap_diffuse_mod(n_geom, n_geom, l_grazing, 0.9);
    assert!(
        (flat_mod - 1.0).abs() < 1e-6,
        "flat normal must not shift brightness, got {flat_mod}"
    );
    // Zero directionality MUST produce exact 1.0 even with a tilted detail normal.
    let tilted_toward = Vec3::new(0.5, 0.866, 0.0).normalize();
    assert!((deluxemap_diffuse_mod(n_geom, tilted_toward, l_grazing, 0.0) - 1.0).abs() < 1e-6);

    // Grazing sunlight on stone bevel: facing sun brightens, facing away darkens.
    let tilted_away = Vec3::new(-0.5, 0.866, 0.0).normalize();
    let mod_lit = deluxemap_diffuse_mod(n_geom, tilted_toward, l_grazing, 0.85);
    let mod_shadow = deluxemap_diffuse_mod(n_geom, tilted_away, l_grazing, 0.85);
    assert!(
        mod_lit > 1.25,
        "sun-facing brick bevel should brighten: {mod_lit}"
    );
    assert!(
        mod_shadow < 0.80,
        "away-facing brick bevel should darken: {mod_shadow}"
    );

    // GGX specular at the mirror reflection half-vector: smooth metal & wet stone glint
    // brightly, while rough sandstone stays matte.
    let v = Vec3::new(-0.6, 0.8, 0.0).normalize();
    let l = Vec3::new(0.6, 0.8, 0.0).normalize();
    let lm = Vec3::splat(0.65);

    let spec_metal = deluxemap_ggx_specular(
        Vec3::Y,
        v,
        l,
        lm,
        0.85,
        0.32,
        0.85,
        Vec3::splat(0.6),
        Vec3::splat(0.5),
    );
    let spec_wet_stone = deluxemap_ggx_specular(
        Vec3::Y,
        v,
        l,
        lm,
        0.85,
        0.22,
        0.0,
        Vec3::splat(0.4),
        Vec3::splat(0.65),
    );
    let spec_rough_stone = deluxemap_ggx_specular(
        Vec3::Y,
        v,
        l,
        lm,
        0.85,
        0.90,
        0.0,
        Vec3::splat(0.5),
        Vec3::splat(0.5),
    );
    assert!(
        spec_metal.x > 0.4,
        "smooth metal should produce strong baked GGX highlight, got {spec_metal:?}"
    );
    assert!(
        spec_wet_stone.x > 0.2,
        "wet stone should produce clear baked GGX highlight, got {spec_wet_stone:?}"
    );
    assert!(
        spec_rough_stone.x < 0.01,
        "rough stone must stay matte, got {spec_rough_stone:?}"
    );
}

#[test]
fn synthesize_pages_rasterizes_planar_face_and_respects_none_homepath() {
    let verts = vec![
        BspDrawVert {
            position: glam::Vec3::new(0.0, 0.0, 0.0),
            uv0: glam::Vec2::ZERO,
            uv1: glam::Vec2::new(0.1, 0.1),
            normal: glam::Vec3::Z,
            color: [255; 4],
        },
        BspDrawVert {
            position: glam::Vec3::new(256.0, 0.0, 0.0),
            uv0: glam::Vec2::X,
            uv1: glam::Vec2::new(0.9, 0.1),
            normal: glam::Vec3::Z,
            color: [255; 4],
        },
        BspDrawVert {
            position: glam::Vec3::new(256.0, 256.0, 0.0),
            uv0: glam::Vec2::ONE,
            uv1: glam::Vec2::new(0.9, 0.9),
            normal: glam::Vec3::Z,
            color: [255; 4],
        },
        BspDrawVert {
            position: glam::Vec3::new(0.0, 256.0, 0.0),
            uv0: glam::Vec2::Y,
            uv1: glam::Vec2::new(0.1, 0.9),
            normal: glam::Vec3::Z,
            color: [255; 4],
        },
    ];
    let face = BspFace {
        shader_num: 0,
        fog_num: -1,
        face_type: FaceType::Planar,
        first_vert: 0,
        num_verts: 4,
        first_index: 0,
        num_indexes: 6,
        lightmap_num: 0,
        lightmap_x: 0,
        lightmap_y: 0,
        lightmap_width: 128,
        lightmap_height: 128,
        lightmap_origin: glam::Vec3::ZERO,
        lightmap_vecs: [glam::Vec3::X, glam::Vec3::Y, glam::Vec3::Z],
        patch_width: 0,
        patch_height: 0,
    };
    let bsp = make_test_bsp(
        Vec::new(),
        vec![make_entity(&[
            ("classname", "light"),
            ("origin", "128 128 96"),
            ("light", "350"),
        ])],
        LightGrid::empty(),
        vec![face],
        verts,
        vec![0, 1, 2, 0, 2, 3],
    );
    let clip = ClipMap::from_bsp(&bsp);
    let shaders = ShaderLibrary::new();
    let mut images = Assets::<Image>::default();
    let lm_handle = images.add(Image::default());
    let lightmaps = MapLightmaps {
        pages: vec![lm_handle],
        tiles: vec![LightmapTile {
            page: 0,
            uv_rect: Rect::new(0.0, 0.0, 1.0, 1.0),
            inset: LightmapTile::half_texel_inset(128, 128),
        }],
    };

    let deluxemaps = build_map_deluxemaps(
        &bsp,
        &clip,
        &shaders,
        &lightmaps,
        "maps/test_room.bsp",
        None,
        &mut images,
    );
    assert_eq!(deluxemaps.source, DeluxemapSource::Synthesized);
    assert_eq!(deluxemaps.len(), 1);
    let img = images
        .get(deluxemaps.page(0).expect("page 0"))
        .expect("uploaded image");
    assert_eq!(img.texture_descriptor.format, TextureFormat::Rgba8Unorm);
    // Center texel directly beneath the lamp at (128, 128, 96) must point +Y in Bevy space.
    let w = img.texture_descriptor.size.width as usize;
    let h = img.texture_descriptor.size.height as usize;
    let center = ((h / 2) * w + (w / 2)) * 4;
    let data = img.data.as_ref().expect("image bytes");
    let (dir, d) = decode_deluxemap_texel([
        data[center],
        data[center + 1],
        data[center + 2],
        data[center + 3],
    ]);
    assert!(
        dir.dot(Vec3::Y) > 0.95,
        "center under overhead lamp should point +Y, got {dir:?}"
    );
    assert!(
        d > 0.6,
        "center under overhead lamp should be strongly directional, got {d}"
    );
}
