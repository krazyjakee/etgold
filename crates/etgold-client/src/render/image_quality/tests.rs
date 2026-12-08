use bevy::image::ImageFilterMode;
use bevy::prelude::*;
use bevy::render::render_resource::TextureFormat;
use etgold_cvar::{CvarFlags, CvarRegistry};
use image::RgbaImage;

use super::mips::*;
use super::normals::*;
use super::streaming::*;
use super::*;
use crate::hardware_profile::HardwareTier;
use crate::render::lighting::DEFAULT_LIGHTMAP_OVERBRIGHT;

/// Downsamples an sRGB `RgbaImage` by 2× in linear light using the 4-tap alpha-weighted
/// Mitchell-Netravali filter.
fn downsample_half_linear_srgb(src: &RgbaImage, clamped: bool) -> RgbaImage {
    let (w, h) = src.dimensions();
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = vec![0_u8; (nw as usize) * (nh as usize) * 4];
    downsample_half_srgb_linear_hq(src.as_raw(), w as usize, h as usize, clamped, &mut out);
    RgbaImage::from_raw(nw, nh, out).expect("exact RGBA8 mip buffer length")
}

fn checker(w: u32, h: u32) -> RgbaImage {
    RgbaImage::from_fn(w, h, |x, y| {
        if (x + y) % 2 == 0 {
            image::Rgba([255, 255, 255, 255])
        } else {
            image::Rgba([0, 0, 0, 255])
        }
    })
}

#[test]
fn mip_chain_reaches_1x1_and_averages() {
    assert_eq!(mip_level_count(256, 256), 9);
    assert_eq!(mip_level_count(256, 64), 9);
    assert_eq!(mip_level_count(1, 1), 1);
    assert_eq!(mip_level_count(3, 1), 2);

    let mut chain = vec![checker(8, 4)];
    while chain.len() < mip_level_count(8, 4) as usize {
        chain.push(downsample_half(chain.last().expect("non-empty chain")));
    }
    let dims: Vec<(u32, u32)> = chain.iter().map(RgbaImage::dimensions).collect();
    assert_eq!(dims, vec![(8, 4), (4, 2), (2, 1), (1, 1)]);
    // A 1-pixel checkerboard averages to mid grey: no aliasing shimmer at a distance.
    let p = chain[1].get_pixel(0, 0).0;
    assert!((126..=129).contains(&p[0]), "{p:?}");
}

#[test]
fn world_textures_get_a_mip_chain() {
    // Distant floor textures must generate a full mip chain (mip count above 1).
    let img = build_texture_image(&checker(256, 256), TextureFormat::Rgba8UnormSrgb, true);
    assert_eq!(img.texture_descriptor.mip_level_count, 9);
    let expected: usize = (0..9).map(|l| (256_usize >> l).pow(2) * 4).sum();
    assert_eq!(img.data.as_ref().map(Vec::len), Some(expected));

    let flat = build_texture_image(&checker(64, 64), TextureFormat::Rgba8UnormSrgb, false);
    assert_eq!(flat.texture_descriptor.mip_level_count, 1);
    assert_eq!(flat.data.as_ref().map(Vec::len), Some(64 * 64 * 4));
}

#[test]
fn clamped_mip_chain_preserves_transparent_and_black_outer_borders() {
    // 16x16 bright center ring surrounded by pure transparent border pixels (like Radar's
    // `clampmap` puddle ripple decals under `tcMod stretch`).
    let ring = RgbaImage::from_fn(16, 16, |x, y| {
        if (2..14).contains(&x) && (2..14).contains(&y) {
            image::Rgba([255, 255, 255, 255])
        } else {
            image::Rgba([0, 0, 0, 0])
        }
    });
    let img = build_texture_image_with_filter(
        &ring,
        TextureFormat::Rgba8UnormSrgb,
        true,
        true,
        MipFilterMode::LinearHighQuality,
    );
    let data = img.data.as_ref().expect("mip data");
    // Mip 1 (8x8) starts after mip 0 (16x16 * 4 = 1024 bytes); its perimeter must stay clear.
    let mip1 = &data[16 * 16 * 4..16 * 16 * 4 + 8 * 8 * 4];
    for x in 0..8 {
        assert_eq!(&mip1[x * 4..x * 4 + 4], &[0, 0, 0, 0]);
        let bot = (7 * 8 + x) * 4;
        assert_eq!(&mip1[bot..bot + 4], &[0, 0, 0, 0]);
    }
}

#[test]
fn r8unorm_mip_chain_and_invalid_inputs_are_handled_safely() {
    // 1-channel R8Unorm height map mip chain.
    let raw_r8 = vec![128_u8; 16 * 8];
    let r8 = build_texture_image_from_raw(16, 8, raw_r8, TextureFormat::R8Unorm, true);
    assert_eq!(r8.texture_descriptor.size.width, 16);
    assert_eq!(r8.texture_descriptor.size.height, 8);
    assert_eq!(r8.texture_descriptor.mip_level_count, 5);
    assert_eq!(
        r8.data.as_ref().map(Vec::len),
        Some(16 * 8 + 8 * 4 + 4 * 2 + 2 + 1)
    );

    // Invalid 0-dimension or length-mismatched buffers degrade to a valid 1×1 texture.
    let zero = build_texture_image_from_raw(0, 16, Vec::new(), TextureFormat::Rgba8Unorm, true);
    assert_eq!(zero.texture_descriptor.size.width, 1);
    assert_eq!(zero.texture_descriptor.size.height, 1);
    assert_eq!(zero.texture_descriptor.mip_level_count, 1);
    assert_eq!(zero.data.as_ref().map(Vec::len), Some(4));

    let bad_r8 = build_texture_image_from_raw(8, 8, vec![0_u8; 3], TextureFormat::R8Unorm, true);
    assert_eq!(bad_r8.texture_descriptor.size.width, 1);
    assert_eq!(bad_r8.texture_descriptor.size.height, 1);
    assert_eq!(bad_r8.data.as_ref().map(Vec::len), Some(1));

    // Oversized textures are downscaled to <= MAX_TEXTURE_DIM before mip allocation.
    let wide_w = MAX_TEXTURE_DIM + 2;
    let wide = build_texture_image_from_raw(
        wide_w,
        2,
        vec![200_u8; (wide_w as usize) * 2],
        TextureFormat::R8Unorm,
        false,
    );
    assert!(wide.texture_descriptor.size.width <= MAX_TEXTURE_DIM);
    assert_eq!(wide.texture_descriptor.size.height, 1);
    assert_eq!(
        wide.data.as_ref().map(Vec::len),
        Some(wide.texture_descriptor.size.width as usize)
    );
}

#[test]
fn picmip_2_quarters_dimensions_except_nopicmip() {
    let quality = TextureQuality {
        picmip: 2,
        ..TextureQuality::default()
    };
    let normal = TextureLoadFlags::default();
    let nopicmip = TextureLoadFlags {
        allow_picmip: false,
        mipmaps: true,
    };
    assert_eq!(normal.picmip_levels(&quality), 2);
    assert_eq!(nopicmip.picmip_levels(&quality), 0);

    let src = checker(256, 128);
    let scaled = apply_picmip(src.clone(), normal.picmip_levels(&quality));
    assert_eq!(scaled.dimensions(), (64, 32));
    let kept = apply_picmip(src, nopicmip.picmip_levels(&quality));
    assert_eq!(kept.dimensions(), (256, 128));
    // Never below 1 pixel.
    assert_eq!(apply_picmip(checker(2, 1), 3).dimensions(), (1, 1));
}

#[test]
fn shader_flags_map_to_load_flags() {
    let mut lib = etgold_shader::ShaderLibrary::default();
    lib.add_script(
        "models/foliage/grass\n{\n nopicmip\n {\n  map a.tga\n }\n}\n\
         gfx/hud/x\n{\n nomipmaps\n {\n  map b.tga\n }\n}\n\
         textures/x/y\n{\n {\n  map c.tga\n }\n}\n",
    );
    let grass = TextureLoadFlags::for_shader(&lib.get_or_default("models/foliage/grass"));
    assert!(!grass.allow_picmip && grass.mipmaps);
    let hud = TextureLoadFlags::for_shader(&lib.get_or_default("gfx/hud/x"));
    assert!(!hud.allow_picmip && !hud.mipmaps);
    let wall = TextureLoadFlags::for_shader(&lib.get_or_default("textures/x/y"));
    assert_eq!(wall, TextureLoadFlags::default());
}

#[test]
fn texture_mode_and_anisotropy_select_valid_samplers() {
    assert_eq!(
        TextureFilterMode::parse("gl_linear_mipmap_nearest"),
        Some(TextureFilterMode::LinearMipmapNearest)
    );
    assert_eq!(TextureFilterMode::parse("bogus"), None);

    let q = TextureQuality {
        anisotropy: 12,
        ..TextureQuality::default()
    };
    assert_eq!(q.effective_anisotropy(true), 8);
    assert_eq!(q.effective_anisotropy(false), 1);
    let desc = q.sampler_descriptor(false, true);
    assert_eq!(desc.anisotropy_clamp, 8);
    assert_eq!(desc.mipmap_filter, ImageFilterMode::Linear);

    // Nearest filtering must never request anisotropy (wgpu validation).
    let nearest = TextureQuality {
        filter: TextureFilterMode::NearestMipmapNearest,
        anisotropy: 16,
        ..TextureQuality::default()
    };
    assert_eq!(nearest.sampler_descriptor(true, true).anisotropy_clamp, 1);
    assert_eq!(
        TextureQuality {
            anisotropy: 16,
            ..TextureQuality::default()
        }
        .effective_anisotropy(true),
        16
    );
}

#[test]
fn overbright_bits_and_color_grading() {
    assert!((lightmap_overbright_from_bits(2) - DEFAULT_LIGHTMAP_OVERBRIGHT).abs() < 1e-6);
    assert!((lightmap_overbright_from_bits(3) - 2.0 * DEFAULT_LIGHTMAP_OVERBRIGHT).abs() < 1e-6);
    assert!((lightmap_overbright_from_bits(0) - 0.25 * DEFAULT_LIGHTMAP_OVERBRIGHT).abs() < 1e-6);
    assert_eq!(
        lightmap_overbright_from_bits(9),
        lightmap_overbright_from_bits(4)
    );

    let b = BrightnessSettings {
        gamma: 2.0,
        intensity: 2.0,
        ..BrightnessSettings::default()
    };
    let grading = b.color_grading();
    // Bevy applies `pow(x, 1 / section.gamma)`: r_gamma 2 must brighten (x^0.5).
    assert!((grading.midtones.gamma - 2.0).abs() < 1e-6);
    assert!((grading.shadows.gamma - 2.0).abs() < 1e-6);
    assert!((grading.global.exposure - 1.0).abs() < 1e-6);
    assert!(!b.is_neutral_grading());
    // Stock ET:Legacy gamma 1.3 is not neutral; gamma 1.0 is.
    assert!(!BrightnessSettings::default().is_neutral_grading());
    assert!(
        BrightnessSettings {
            gamma: 1.0,
            ..BrightnessSettings::default()
        }
        .is_neutral_grading()
    );
    assert!((DEFAULT_LIGHTMAP_OVERBRIGHT - 4.0).abs() < 1e-6);
}

#[test]
fn cvar_state_reads_registry_with_defaults() {
    let mut reg = CvarRegistry::new();
    register_render_cvars(&mut reg);
    assert_eq!(
        RenderCvarState::from_registry(&reg),
        RenderCvarState::default()
    );

    reg.set("r_picmip", "2").expect("set");
    reg.set("r_gamma", "1.6").expect("set");
    reg.set("r_textureMode", "GL_LINEAR_MIPMAP_NEAREST")
        .expect("set");
    reg.set("r_ext_texture_filter_anisotropic", "0")
        .expect("set");
    reg.set("r_fastsky", "1").expect("set");
    reg.set("r_drawfoliage", "5").expect("set");
    // `r_picmip` / `r_textureMode` are latched until `vid_restart`.
    assert_eq!(RenderCvarState::from_registry(&reg).texture.picmip, 0);
    reg.apply_latched();
    let s = RenderCvarState::from_registry(&reg);
    assert_eq!(s.texture.picmip, 2);
    assert!((s.brightness.gamma - 1.6).abs() < 1e-6);
    assert_eq!(s.texture.filter, TextureFilterMode::LinearMipmapNearest);
    assert_eq!(s.texture.anisotropy, 1);
    assert!(s.fast_sky);
    assert_eq!(s.draw_foliage, 2.0);
}

#[test]
fn r_overbrightbits_is_tracked_and_latched_with_the_lightmap_cvars() {
    let mut reg = CvarRegistry::new();
    register_render_cvars(&mut reg);
    for name in LATCHED_RENDER_CVARS {
        assert!(
            reg.get(name)
                .is_some_and(|c| c.flags().contains(CvarFlags::LATCH)),
            "{name} must be latched"
        );
    }
    assert!(
        !reg.get("r_gamma")
            .is_some_and(|c| c.flags().contains(CvarFlags::LATCH))
    );
    let stock = RenderCvarState::from_registry(&reg);
    assert_eq!(stock.brightness.effective_lightmap_bits(), 2);

    // `r_overBrightBits 1` shifts lightmaps by `2 - 1` on the first load too (no clobber).
    reg.set("r_overBrightBits", "1").expect("set");
    reg.apply_latched();
    let s = RenderCvarState::from_registry(&reg);
    assert_eq!(s.brightness.overbright_bits, 1);
    assert_eq!(s.brightness.effective_lightmap_bits(), 1);
    assert!(
        (s.brightness.lightmap_overbright() - 0.5 * stock.brightness.lightmap_overbright()).abs()
            < 1e-6
    );
    reg.set("r_overBrightBits", "9").expect("set");
    reg.apply_latched();
    assert_eq!(
        RenderCvarState::from_registry(&reg)
            .brightness
            .effective_lightmap_bits(),
        0
    );
}

#[test]
fn r_dynamiclight_is_registered_and_read() {
    let mut reg = CvarRegistry::new();
    register_render_cvars(&mut reg);
    assert!(RenderCvarState::from_registry(&reg).dynamic_lights);
    reg.set("r_dynamiclight", "0").expect("set");
    assert!(!RenderCvarState::from_registry(&reg).dynamic_lights);
}

#[test]
fn linear_light_srgb_mips_preserve_brightness_unlike_naive_srgb_box() {
    let src = checker(16, 16);
    let box_mip = downsample_half(&src);
    let linear_mip = downsample_half_linear_srgb(&src, false);

    // Naive sRGB 2×2 box averages bytes (255 + 0) / 2 ≈ 128 (~0.216 linear, >2× too dark).
    let box_val = box_mip.get_pixel(2, 2).0[0];
    assert!((126..=129).contains(&box_val), "box={box_val}");

    // Linear-light filter averages 0.5 linear light -> sRGB ~188 (true physical energy).
    let lin_val = linear_mip.get_pixel(2, 2).0[0];
    assert!(
        (185..=190).contains(&lin_val),
        "expected ~188 sRGB for 50% linear energy, got {lin_val}"
    );
    assert!(lin_val > box_val + 50);

    // ClassicBox mode preserves exact stock sRGB box output; LinearHighQuality uses linear LUT.
    let classic_img = build_texture_image_with_filter(
        &src,
        TextureFormat::Rgba8UnormSrgb,
        true,
        false,
        MipFilterMode::ClassicBox,
    );
    let hq_img = build_texture_image_with_filter(
        &src,
        TextureFormat::Rgba8UnormSrgb,
        true,
        false,
        MipFilterMode::LinearHighQuality,
    );
    assert_eq!(classic_img.texture_descriptor.mip_level_count, 5);
    assert_eq!(hq_img.texture_descriptor.mip_level_count, 5);
    let mip1_offset = 16 * 16 * 4;
    let classic_mip1_r = classic_img.data.as_ref().unwrap()[mip1_offset];
    let hq_mip1_r = hq_img.data.as_ref().unwrap()[mip1_offset];
    assert!((126..=129).contains(&classic_mip1_r));
    assert!((185..=190).contains(&hq_mip1_r));
}

#[test]
fn linear_hq_mips_keep_colour_when_alpha_is_uniformly_zero() {
    // Opaque-shader TGAs sometimes ship a blank alpha channel (`logs_sd/ring`, Radar stump
    // tops); alpha weighting must not turn every mip below level 0 black.
    let wood = RgbaImage::from_pixel(8, 8, image::Rgba([160, 120, 60, 0]));
    let mut level = wood;
    for _ in 0..3 {
        level = downsample_half_linear_srgb(&level, false);
        for px in level.pixels() {
            assert!(
                (i16::from(px[0]) - 160).abs() <= 2
                    && (i16::from(px[1]) - 120).abs() <= 2
                    && (i16::from(px[2]) - 60).abs() <= 2
                    && px[3] == 0,
                "zero-alpha texture must keep its colour in mips: {px:?}"
            );
        }
    }
}

#[test]
fn linear_hq_mip_alpha_premultiply_prevents_dark_cutout_halos() {
    // Bright green foliage pixels surrounded by transparent black background (typical cutout).
    let leaf = RgbaImage::from_fn(8, 8, |x, y| {
        if (2..6).contains(&x) && (2..6).contains(&y) {
            image::Rgba([40, 220, 40, 255])
        } else {
            image::Rgba([0, 0, 0, 0])
        }
    });
    let naive = downsample_half(&leaf);
    let hq = downsample_half_linear_srgb(&leaf, true);

    // Edge texel adjacent to transparent black: naive darkens green, HQ preserves pure green.
    let hq_edge = hq.get_pixel(0, 0).0;
    let hq_inner = hq.get_pixel(1, 1).0;
    assert!(
        hq_inner[3] >= 190,
        "leaf interior remains opaque: {hq_inner:?}"
    );
    assert!(
        (i16::from(hq_inner[1]) - 220).abs() <= 2,
        "leaf RGB preserved without black halo bleed: {hq_inner:?}"
    );
    if hq_edge[3] > 0 {
        assert!(
            (i16::from(hq_edge[1]) - 220).abs() <= 3,
            "translucent edge keeps pure leaf color instead of dark fringe: {hq_edge:?}"
        );
    }
    // Contrast against a 2×2 boundary block where naive box halves green from 220 to 110.
    let half_cutout = RgbaImage::from_fn(4, 4, |x, _| {
        if x < 2 {
            image::Rgba([0, 220, 0, 255])
        } else {
            image::Rgba([0, 0, 0, 0])
        }
    });
    let naive_half = downsample_half(&half_cutout);
    let hq_half = downsample_half_linear_srgb(&half_cutout, true);
    assert!(naive_half.get_pixel(1, 0).0[1] == 0);
    // Any texel with partial alpha in HQ retains green ≈ 220 (zero black fringe).
    for px in hq_half.pixels() {
        if px[3] > 0 {
            assert!(
                (i16::from(px[1]) - 220).abs() <= 2,
                "partial-alpha texel must not darken: {px:?}"
            );
        }
    }
    let _ = naive;
}

#[test]
fn normal_mip_renormalization_and_toksvig_roughness_variance_are_monotonic() {
    // Monotonicity and boundary values of toksvig_roughness_variance.
    assert_eq!(toksvig_roughness_variance(1.0), 0.0);
    assert_eq!(toksvig_roughness_variance(f32::NAN), 0.0);
    let v_95 = toksvig_roughness_variance(0.95);
    let v_80 = toksvig_roughness_variance(0.80);
    let v_50 = toksvig_roughness_variance(0.50);
    assert!(v_95 > 0.0);
    assert!(v_80 > v_95);
    assert!(v_50 > v_80);
    assert!(apply_toksvig_roughness(0.3, 1.0) - 0.3 < 1e-6);
    assert!(apply_toksvig_roughness(0.3, 0.7) > 0.35);

    // Opposing tilted normals (+X / -X checkerboard) lose vector length when averaged.
    let w = 16u32;
    let h = 16u32;
    let mut noisy_normal = Vec::with_capacity((w * h * 4) as usize);
    let mut flat_normal = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            let sign = if (x + y) % 2 == 0 { 1.0_f32 } else { -1.0_f32 };
            let nx = 0.75 * sign;
            let nz = (1.0 - nx * nx).sqrt();
            noisy_normal.extend_from_slice(&[
                ((nx * 0.5 + 0.5) * 255.0).round() as u8,
                128,
                ((nz * 0.5 + 0.5) * 255.0).round() as u8,
                255,
            ]);
            flat_normal.extend_from_slice(&[128, 128, 255, 255]);
        }
    }
    let (noisy_img, noisy_lengths) = build_normal_texture_image_from_raw(w, h, noisy_normal, true);
    let (_flat_img, flat_lengths) = build_normal_texture_image_from_raw(w, h, flat_normal, true);

    // Every renormalized mip texel stays close to unit length (~1.0), never crushed flat.
    let mip1_start = (w * h * 4) as usize;
    let mip1_end = mip1_start + ((w / 2) * (h / 2) * 4) as usize;
    let noisy_data = noisy_img.data.as_ref().unwrap();
    for px in noisy_data[mip1_start..mip1_end].as_chunks::<4>().0 {
        let nx = f32::from(px[0]) * (2.0 / 255.0) - 1.0;
        let ny = f32::from(px[1]) * (2.0 / 255.0) - 1.0;
        let nz = f32::from(px[2]) * (2.0 / 255.0) - 1.0;
        let len = (nx * nx + ny * ny + nz * nz).sqrt();
        assert!((len - 1.0).abs() < 0.03, "renormalized mip length={len}");
    }

    // Recorded average normal length shrinks for noisy normals and stays ~1.0 for flat.
    let noisy_len1 = noisy_lengths.sample_length(1, 0, 0, w / 2, h / 2);
    let flat_len1 = flat_lengths.sample_length(1, 0, 0, w / 2, h / 2);
    assert!(
        noisy_len1 < 0.75,
        "expected shrunk avg normal length, got {noisy_len1}"
    );
    assert!(
        flat_len1 > 0.99,
        "expected ~1.0 flat normal length, got {flat_len1}"
    );

    // Pairing ORM roughness with noisy normal lengths raises distant mip roughness, while flat
    // normals keep roughness unchanged.
    let base_r_u8 = (0.30 * 255.0_f32).round() as u8;
    let orm_raw: Vec<u8> = (0..(w * h))
        .flat_map(|_| [255, base_r_u8, 0, 255])
        .collect();
    let orm_noisy =
        build_orm_texture_image_from_raw(w, h, orm_raw.clone(), true, Some(&noisy_lengths));
    let orm_flat = build_orm_texture_image_from_raw(w, h, orm_raw, true, Some(&flat_lengths));
    let r_noisy_mip1 = orm_noisy.data.as_ref().unwrap()[mip1_start + 1];
    let r_flat_mip1 = orm_flat.data.as_ref().unwrap()[mip1_start + 1];
    assert!(
        r_noisy_mip1 > r_flat_mip1 + 35,
        "Toksvig AA must roughen noisy normal mips: noisy={r_noisy_mip1}, flat={r_flat_mip1}"
    );
    assert!((i16::from(r_flat_mip1) - i16::from(base_r_u8)).abs() <= 1);
}

#[test]
fn compressed_bc7_dds_parses_slices_and_cuts_vram_4x() {
    // Construct a minimal valid DX10 BC7 1024x1024 DDS with 3 mip levels (1024, 512, 256).
    let w = 1024u32;
    let h = 1024u32;
    let mips = 3u32;
    let mip0_bytes = (w / 4) as usize * (h / 4) as usize * 16;
    let mip1_bytes = (w / 8) as usize * (h / 8) as usize * 16;
    let mip2_bytes = (w / 16) as usize * (h / 16) as usize * 16;
    let mut dds = vec![0u8; 148 + mip0_bytes + mip1_bytes + mip2_bytes];
    dds[0..4].copy_from_slice(b"DDS ");
    dds[4..8].copy_from_slice(&124u32.to_le_bytes());
    dds[12..16].copy_from_slice(&h.to_le_bytes());
    dds[16..20].copy_from_slice(&w.to_le_bytes());
    dds[28..32].copy_from_slice(&mips.to_le_bytes());
    dds[80..84].copy_from_slice(&0x4u32.to_le_bytes()); // DDPF_FOURCC
    dds[84..88].copy_from_slice(b"DX10");
    dds[128..132].copy_from_slice(&99u32.to_le_bytes()); // DXGI_FORMAT_BC7_UNORM_SRGB
    dds[132..136].copy_from_slice(&3u32.to_le_bytes()); // TEXTURE2D
    dds[140..144].copy_from_slice(&1u32.to_le_bytes()); // arraySize = 1

    let parsed = parse_compressed_dds(&dds, true, MAX_TEXTURE_DIM).expect("valid BC7 DDS");
    assert_eq!(parsed.format, TextureFormat::Bc7RgbaUnormSrgb);
    assert_eq!(parsed.width, 1024);
    assert_eq!(parsed.height, 1024);
    assert_eq!(parsed.mip_level_count, 3);

    // Slicing 1 top mip yields a 512x512 BC7 texture without decompressing.
    let (sw, sh, smips, sdata) = parsed.slice_from_mip(1).expect("slice");
    assert_eq!((sw, sh, smips), (512, 512, 2));
    assert_eq!(sdata.len(), mip1_bytes + mip2_bytes);

    // BC7 uses ~4× less VRAM than uncompressed RGBA8.
    let bc7_vram =
        estimate_texture_vram_bytes(2048, 2048, TextureFormat::Bc7RgbaUnormSrgb, true, 0);
    let rgba_vram = estimate_texture_vram_bytes(2048, 2048, TextureFormat::Rgba8UnormSrgb, true, 0);
    assert!(
        rgba_vram >= bc7_vram * 3 && bc7_vram * 5 >= rgba_vram,
        "expected ~4x compression: rgba={rgba_vram}, bc7={bc7_vram}"
    );

    // Truncated or non-multiple-of-4 DDS fails cleanly with None (no panic).
    assert!(parse_compressed_dds(&dds[..100], true, MAX_TEXTURE_DIM).is_none());
    assert!(parse_compressed_dds(&dds[..dds.len() - 1], true, MAX_TEXTURE_DIM).is_none());
}

#[test]
fn texture_streaming_budget_hysteresis_and_classic_bypass() {
    let mut images = Assets::<Image>::default();
    let make_handle = |images: &mut Assets<Image>| {
        images.add(build_texture_image_from_raw(
            4,
            4,
            vec![128; 64],
            TextureFormat::Rgba8UnormSrgb,
            true,
        ))
    };

    let mut state = TextureStreamingState::default();
    // `nomipmaps` and `nopicmip` textures must NEVER be registered for streaming.
    let h_nomip = make_handle(&mut images);
    let h_nopic = make_handle(&mut images);
    state.register_entry(TextureStreamEntry {
        handle: h_nomip.clone(),
        vfs_path: "gfx/hud/icon".to_owned(),
        full_width: 2048,
        full_height: 2048,
        format: TextureFormat::Rgba8UnormSrgb,
        clamped: true,
        flags: TextureLoadFlags::ui(),
        mip_filter: MipFilterMode::LinearHighQuality,
        compressed_dds: false,
        current_mip_skip: 0,
        base_mip_skip: 2,
        bounds: Vec::new(),
        last_distance: 0.0,
        last_in_pvs: true,
        cooldown_remaining: 0.0,
        demoted_tail: None,
        in_flight_target_skip: None,
    });
    state.register_entry(TextureStreamEntry {
        handle: h_nopic.clone(),
        vfs_path: "textures/test/nopicmip".to_owned(),
        full_width: 2048,
        full_height: 2048,
        format: TextureFormat::Rgba8UnormSrgb,
        clamped: false,
        flags: TextureLoadFlags {
            allow_picmip: false,
            mipmaps: true,
        },
        mip_filter: MipFilterMode::LinearHighQuality,
        compressed_dds: false,
        current_mip_skip: 0,
        base_mip_skip: 2,
        bounds: Vec::new(),
        last_distance: 0.0,
        last_in_pvs: true,
        cooldown_remaining: 0.0,
        demoted_tail: None,
        in_flight_target_skip: None,
    });
    assert!(state.is_empty(), "nomipmaps/nopicmip must bypass streaming");

    // Register two 2048px HD textures starting at base_mip_skip = 2 (512px = ~1.33 MiB each).
    let h_near = make_handle(&mut images);
    let h_far = make_handle(&mut images);
    let mk_hd =
        |handle: Handle<Image>, path: &str, center: Vec3, cluster: i32| TextureStreamEntry {
            handle,
            vfs_path: path.to_owned(),
            full_width: 2048,
            full_height: 2048,
            format: TextureFormat::Rgba8UnormSrgb,
            clamped: false,
            flags: TextureLoadFlags::default(),
            mip_filter: MipFilterMode::LinearHighQuality,
            compressed_dds: false,
            current_mip_skip: 2,
            base_mip_skip: 2,
            bounds: vec![StreamSurfaceBound {
                center,
                radius: 64.0,
                clusters: vec![cluster],
            }],
            last_distance: f32::INFINITY,
            last_in_pvs: false,
            cooldown_remaining: 0.0,
            demoted_tail: None,
            in_flight_target_skip: None,
        };
    state.register_entry(mk_hd(
        h_near.clone(),
        "textures/hd/near",
        Vec3::new(200.0, 0.0, 0.0),
        1,
    ));
    state.register_entry(mk_hd(
        h_far.clone(),
        "textures/hd/far",
        Vec3::new(400.0, 0.0, 0.0),
        2,
    ));

    // Tight budget: enough for ONE full 2K (~21.3 MiB) + ONE 512px (~1.33 MiB) = 24 MiB,
    // NOT two 2K textures (~42.6 MiB).
    let budget = 24 * 1024 * 1024;
    let actions = state.plan_frame_actions(Vec3::ZERO, 0.016, budget, true, |_| true);
    // Closest texture promotes to mip 0; second texture can only partially promote to mip 1
    // (~5.33 MiB) or stays at base because 21.3 + 5.33 = 26.6 MiB > 24 MiB!
    assert_eq!(
        actions,
        vec![StreamAction::Promote {
            asset_id: h_near.id(),
            target_skip: 0,
        }],
        "closest texture promotes strictly within VRAM budget"
    );
    state.mark_transition_complete(h_near.id(), 0);
    assert!(state.resident_vram_bytes() <= budget);

    // Hysteresis check: after cooldown fully expires (4 × 0.25s = 1.0s > 0.75s), oscillating at
    // 750u (between 640u promote & 896u demote) still causes ZERO transitions!
    for _ in 0..4 {
        let actions_hyst = state.plan_frame_actions(
            Vec3::new(200.0 + 64.0 + 750.0, 0.0, 0.0),
            0.25,
            budget,
            true,
            |_| true,
        );
        assert!(
            !actions_hyst.iter().any(
                |a| matches!(a, StreamAction::Demote { asset_id, .. } if *asset_id == h_near.id())
            ),
            "hysteresis band must prevent thrashing: {actions_hyst:?}"
        );
    }
    assert_eq!(state.entry(h_near.id()).unwrap().cooldown_remaining, 0.0);

    // Shrinking the VRAM budget below current residency forces immediate eviction of promoted
    // textures (even without waiting for cooldown).
    let tiny_budget = 8 * 1024 * 1024;
    let evict =
        state.plan_frame_actions(Vec3::new(200.0, 0.0, 0.0), 0.016, tiny_budget, true, |_| {
            true
        });
    assert_eq!(
        evict,
        vec![StreamAction::Demote {
            asset_id: h_near.id(),
            target_skip: 2,
        }]
    );
    state.mark_transition_complete(h_near.id(), 2);
    assert!(state.resident_vram_bytes() <= tiny_budget);

    // Disabling streaming (e.g. `r_textureStreaming 0` / Classic) restores demoted textures to mip 0.
    let restore = state.plan_frame_actions(Vec3::ZERO, 1.0, tiny_budget, false, |_| true);
    assert_eq!(restore.len(), 2);
    assert!(
        restore
            .iter()
            .all(|a| matches!(a, StreamAction::Promote { target_skip: 0, .. }))
    );
}

#[test]
fn texture_streaming_cvars_and_budget_sanitization() {
    let mut reg = CvarRegistry::new();
    register_render_cvars(&mut reg);
    let default_state = RenderCvarState::from_registry(&reg);
    assert!(default_state.texture_streaming);
    assert_eq!(default_state.texture_vram_budget_mb, 0);

    reg.set("r_textureStreaming", "0").unwrap();
    reg.set("r_textureVramBudgetMb", "512").unwrap();
    let custom = RenderCvarState::from_registry(&reg);
    assert!(!custom.texture_streaming);
    assert_eq!(custom.texture_vram_budget_mb, 512);

    // Auto budget (`0`) resolves from hardware tier; out-of-range values clamp cleanly.
    assert_eq!(
        effective_texture_vram_budget_mb(0, HardwareTier::High),
        3072
    );
    assert_eq!(effective_texture_vram_budget_mb(0, HardwareTier::Mid), 512);
    assert_eq!(effective_texture_vram_budget_mb(0, HardwareTier::Low), 256);
    assert_eq!(
        effective_texture_vram_budget_mb(0, HardwareTier::Software),
        256
    );
    assert_eq!(sanitize_texture_vram_budget_mb(-5), 0);
    assert_eq!(
        sanitize_texture_vram_budget_mb(16),
        MIN_TEXTURE_VRAM_BUDGET_MB
    );
    assert_eq!(
        sanitize_texture_vram_budget_mb(99999),
        MAX_TEXTURE_VRAM_BUDGET_MB
    );
    assert_eq!(streaming_base_dim_for_budget_mb(256), 256);
    assert_eq!(streaming_base_dim_for_budget_mb(512), 512);
    assert_eq!(streaming_base_dim_for_budget_mb(1024), 512);
    assert_eq!(streaming_base_dim_for_budget_mb(3072), 1024);
    assert_eq!(streaming_base_mip_skip(2048, 2048, 512), 2);
    assert_eq!(streaming_base_mip_skip(1024, 1024, 512), 1);
    assert_eq!(streaming_base_mip_skip(512, 512, 512), 0);
}
