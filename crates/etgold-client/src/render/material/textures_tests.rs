use image::{Rgba, RgbaImage};

use super::*;

/// Legacy single-pass 3x3 Sobel normal generator kept as a noise baseline in tests.
fn sobel_normal_rgba(diffuse: &image::RgbaImage) -> (u32, u32, Vec<u8>) {
    let (width, height, luma) = luminance_buffer(diffuse);
    let w = width as usize;
    let h = height as usize;
    let wrap_prev = |i: usize, n: usize| if i == 0 { n - 1 } else { i - 1 };
    let wrap_next = |i: usize, n: usize| if i + 1 == n { 0 } else { i + 1 };
    const STRENGTH: f32 = 0.65;
    let mut out = vec![0_u8; w * h * 4];
    for y in 0..h {
        let row_t = wrap_prev(y, h) * w;
        let row_m = y * w;
        let row_b = wrap_next(y, h) * w;
        for x in 0..w {
            let xl = wrap_prev(x, w);
            let xr = wrap_next(x, w);
            let gx = (luma[row_t + xr] + 2.0 * luma[row_m + xr] + luma[row_b + xr])
                - (luma[row_t + xl] + 2.0 * luma[row_m + xl] + luma[row_b + xl]);
            let gy = (luma[row_b + xl] + 2.0 * luma[row_b + x] + luma[row_b + xr])
                - (luma[row_t + xl] + 2.0 * luma[row_t + x] + luma[row_t + xr]);
            let nx = -gx * STRENGTH;
            let ny = -gy * STRENGTH;
            let nz = 1.0_f32;
            let inv_len = 1.0 / (nx * nx + ny * ny + nz * nz).sqrt();
            let base = (row_m + x) * 4;
            out[base] = ((nx * inv_len * 0.5 + 0.5) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;
            out[base + 1] = ((ny * inv_len * 0.5 + 0.5) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;
            out[base + 2] = ((nz * inv_len * 0.5 + 0.5) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;
            out[base + 3] = 255;
        }
    }
    (width, height, out)
}

fn make_brick_wall() -> RgbaImage {
    let is_mortar = |x: u32, y: u32| {
        let row = y / 16;
        let shift = if row.is_multiple_of(2) { 0 } else { 16 };
        y % 16 < 2 || (x + shift) % 32 < 2
    };
    RgbaImage::from_fn(64, 64, |x, y| {
        if is_mortar(x, y) {
            Rgba([45, 42, 40, 255])
        } else {
            let hash = (x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663)) % 61;
            let v = 165 + hash as u8;
            Rgba([v, v - 15, v - 30, 255])
        }
    })
}

fn procedural_normal_rgba(diffuse: &RgbaImage, class: MaterialClass) -> (u32, u32, Vec<u8>) {
    MultiscaleLuma::from_diffuse(diffuse).normal_rgba(class.normal_strength())
}

fn procedural_roughness_rgba(
    diffuse: &RgbaImage,
    base_roughness: f32,
    metallic: f32,
    class: MaterialClass,
) -> (u32, u32, Vec<u8>) {
    MultiscaleLuma::from_diffuse(diffuse).roughness_orm_rgba(base_roughness, metallic, class)
}

#[test]
fn procedural_normal_map_of_flat_image_is_unit_z_up() {
    let flat = RgbaImage::from_pixel(8, 8, Rgba([128, 128, 128, 255]));
    let (w, h, data) = procedural_normal_rgba(&flat, MaterialClass::Generic);
    assert_eq!((w, h), (8, 8));
    assert_eq!(data.len(), 8 * 8 * 4);
    for chunk in data.as_chunks::<4>().0 {
        assert!((i16::from(chunk[0]) - 128).abs() <= 1);
        assert!((i16::from(chunk[1]) - 128).abs() <= 1);
        assert_eq!(chunk[2], 255);
        assert_eq!(chunk[3], 255);
    }
}

#[test]
fn procedural_normal_map_responds_to_luminance_edges() {
    let mut step = RgbaImage::from_pixel(8, 8, Rgba([20, 20, 20, 255]));
    for y in 0..8 {
        for x in 4..8 {
            step.put_pixel(x, y, Rgba([235, 235, 235, 255]));
        }
    }
    let (_, _, data) = procedural_normal_rgba(&step, MaterialClass::Generic);

    // Pixel on the vertical bright-edge boundary (x=3, y=4) must tilt away from +X (R < 128).
    let idx = (4 * 8 + 3) * 4;
    assert!(
        data[idx] < 100,
        "expected leftward normal tilt on rising X step, got R={}",
        data[idx]
    );
    // Z component remains positive and finite.
    assert!(data[idx + 2] > 128);
}

#[test]
fn procedural_roughness_map_encodes_roughness_in_green_and_metallic_in_blue() {
    let img = RgbaImage::from_pixel(4, 4, Rgba([200, 200, 200, 255]));
    let (_, _, data) = procedural_roughness_rgba(&img, 0.4, 0.85, MaterialClass::Generic);
    // Red = cavity AO (255 on flat), Green = roughness, Blue = metallic (~217).
    assert_eq!(data[0], 255);
    assert!(data[1] > 20 && data[1] < 200);
    assert!((i16::from(data[2]) - 217).abs() <= 2);
}

/// Mean absolute pixel-to-pixel change of the decoded tangent-space normal XY: the
/// high-frequency normal noise that shows up as specular fireflies.
fn normal_roughness(bytes: &[u8], w: usize, h: usize) -> f32 {
    let n = |x: usize, y: usize| {
        let i = (y * w + x) * 4;
        (
            f32::from(bytes[i]) / 127.5 - 1.0,
            f32::from(bytes[i + 1]) / 127.5 - 1.0,
        )
    };
    let mut acc = 0.0;
    let mut count = 0.0;
    for y in 0..h {
        for x in 0..w - 1 {
            let (ax, ay) = n(x, y);
            let (bx, by) = n(x + 1, y);
            acc += (ax - bx).abs() + (ay - by).abs();
            count += 1.0;
        }
    }
    acc / count
}

/// Mean XY tilt magnitude of an RGBA8 tangent-space normal map.
fn mean_normal_tilt(bytes: &[u8]) -> f32 {
    let mut acc = 0.0_f32;
    let mut count = 0.0_f32;
    for px in bytes.as_chunks::<4>().0 {
        let nx = f32::from(px[0]) / 127.5 - 1.0;
        let ny = f32::from(px[1]) / 127.5 - 1.0;
        acc += nx.hypot(ny);
        count += 1.0;
    }
    acc / count.max(1.0)
}

#[test]
fn multiscale_normals_and_heights_are_bounded_clean_and_follow_mortar_relief() {
    let is_mortar = |x: u32, y: u32| {
        let row = y / 16;
        let shift = if row.is_multiple_of(2) { 0 } else { 16 };
        y % 16 < 2 || (x + shift) % 32 < 2
    };
    let wall = make_brick_wall();
    let (normal, height) = generate_multiscale_normal_and_height_map(&wall);
    for img in [&normal, &height] {
        assert_eq!(img.texture_descriptor.size.width, 64);
        assert_eq!(img.texture_descriptor.size.height, 64);
    }
    assert_eq!(normal.texture_descriptor.format, TextureFormat::Rgba8Unorm);
    assert_eq!(height.texture_descriptor.format, TextureFormat::R8Unorm);
    let nb = normal.data.as_ref().expect("normal pixels");
    let hb = height.data.as_ref().expect("height pixels");
    assert_eq!(hb.len(), 64 * 64);

    // The height-only entry point must match the combined generator bit-for-bit.
    let height_only = MultiscaleLuma::from_diffuse(&wall).height_map();
    assert_eq!(
        height_only.texture_descriptor.size,
        height.texture_descriptor.size
    );
    assert_eq!(
        height_only.texture_descriptor.format,
        height.texture_descriptor.format
    );
    assert_eq!(height_only.data, height.data);

    // Every normal is unit length (8-bit quantization aside) and faces outwards: no
    // inverted or grazing normals that would blow up POM / specular.
    for px in nb.as_chunks::<4>().0 {
        let v = Vec3::new(
            f32::from(px[0]) / 127.5 - 1.0,
            f32::from(px[1]) / 127.5 - 1.0,
            f32::from(px[2]) / 127.5 - 1.0,
        );
        assert!((v.length() - 1.0).abs() < 0.03, "normal {v:?}");
        assert!(v.z > 0.5, "normal tilts too far: {v:?}");
        assert_eq!(px[3], 255);
    }

    // Heights use the full range and put mortar clearly below the bricks.
    let (mut mortar, mut brick, mut nm, mut nb_count) = (0.0, 0.0, 0.0, 0.0);
    let (mut lo, mut hi) = (255u8, 0u8);
    for y in 0..64u32 {
        for x in 0..64u32 {
            let v = hb[(y * 64 + x) as usize];
            lo = lo.min(v);
            hi = hi.max(v);
            if is_mortar(x, y) {
                mortar += f32::from(v);
                nm += 1.0;
            } else {
                brick += f32::from(v);
                nb_count += 1.0;
            }
        }
    }
    assert_eq!((lo, hi), (0, 255), "normalized height range");
    let (mortar, brick) = (mortar / nm, brick / nb_count);
    assert!(brick - mortar > 60.0, "mortar {mortar} vs brick {brick}");

    // Default procedural normals now use MultiscaleLuma and are cleaner than legacy Sobel.
    let (sw, sh, sobel) = sobel_normal_rgba(&wall);
    let (pw, ph, default_proc) = procedural_normal_rgba(&wall, MaterialClass::Generic);
    let sobel_rough = normal_roughness(&sobel, sw as usize, sh as usize);
    let multi_rough = normal_roughness(nb, 64, 64);
    let default_rough = normal_roughness(&default_proc, pw as usize, ph as usize);
    assert!(
        multi_rough < sobel_rough * 0.8,
        "multi-scale {multi_rough} vs Sobel {sobel_rough}"
    );
    assert!(
        default_rough < sobel_rough * 0.8,
        "default multiscale {default_rough} vs Sobel {sobel_rough}"
    );

    // A flat texture gives flat normals and a mid height (POM no-op), never NaN bytes.
    let flat = RgbaImage::from_pixel(16, 16, Rgba([120, 120, 120, 255]));
    let (fnorm, fheight) = generate_multiscale_normal_and_height_map(&flat);
    for px in fnorm.data.as_ref().unwrap().as_chunks::<4>().0 {
        assert_eq!(&px[..3], &[128, 128, 255]);
    }
    assert_eq!(fheight.texture_descriptor.format, TextureFormat::R8Unorm);
    assert_eq!(fheight.data.as_ref().unwrap().len(), 16 * 16);
    for &b in fheight.data.as_ref().unwrap() {
        assert_eq!(b, 128);
    }

    // Large textures are downscaled to <= 512 px before CPU extraction.
    let big = RgbaImage::from_pixel(2048, 512, Rgba([90, 90, 90, 255]));
    let (bn, bh) = generate_multiscale_normal_and_height_map(&big);
    assert_eq!(
        (
            bn.texture_descriptor.size.width,
            bn.texture_descriptor.size.height
        ),
        (512, 128)
    );
    assert_eq!(bh.texture_descriptor.size.width, 512);
    assert_eq!(bh.texture_descriptor.format, TextureFormat::R8Unorm);
    assert_eq!(bh.data.as_ref().unwrap().len(), 512 * 128);
}

#[test]
fn per_class_multiscale_normals_scale_relief_by_material_class() {
    let wall = make_brick_wall();
    let (_, _, stone) = procedural_normal_rgba(&wall, MaterialClass::RoughStone);
    let (_, _, painted) = procedural_normal_rgba(&wall, MaterialClass::PaintedArmor);
    let (_, _, snow) = procedural_normal_rgba(&wall, MaterialClass::Snow);
    let (_, _, glass) = procedural_normal_rgba(&wall, MaterialClass::Glass);

    let t_stone = mean_normal_tilt(&stone);
    let t_painted = mean_normal_tilt(&painted);
    let t_snow = mean_normal_tilt(&snow);
    let t_glass = mean_normal_tilt(&glass);

    assert!(
        t_stone > t_painted * 1.5,
        "stone {t_stone} should have much crisper relief than painted armor {t_painted}"
    );
    assert!(
        t_painted > t_glass * 2.5,
        "painted armor {t_painted} should exceed near-flat glass {t_glass}"
    );
    assert!(
        t_snow > t_glass * 2.0 && t_snow < t_stone * 0.6,
        "snow {t_snow} should have subtle grain between glass {t_glass} and stone {t_stone}"
    );
}

#[test]
fn procedural_roughness_respects_material_class_bounds_and_local_contrast() {
    let wall = make_brick_wall();
    let is_mortar = |x: u32, y: u32| {
        let row = y / 16;
        let shift = if row.is_multiple_of(2) { 0 } else { 16 };
        y % 16 < 2 || (x + shift) % 32 < 2
    };

    for class in [
        MaterialClass::RoughStone,
        MaterialClass::WetStone,
        MaterialClass::BareMetal,
        MaterialClass::PaintedArmor,
        MaterialClass::Snow,
    ] {
        let (base_r, base_m, _) = class.base_pbr();
        let (min_r, max_r) = class.roughness_range();
        let (_, _, orm) = procedural_roughness_rgba(&wall, base_r, base_m, class);

        let mut lo = f32::INFINITY;
        let mut hi = f32::NEG_INFINITY;
        for px in orm.as_chunks::<4>().0 {
            let r = f32::from(px[1]) / 255.0;
            lo = lo.min(r);
            hi = hi.max(r);
            assert!(
                r >= min_r - 0.005 && r <= max_r + 0.005,
                "{class:?} roughness {r} escaped bounds [{min_r}, {max_r}]"
            );
        }
        assert!(
            hi - lo > 0.04,
            "{class:?} should exhibit contrast-driven roughness variance ({lo}..{hi})"
        );
    }

    // Mortar crevices must be rougher than brick faces on RoughStone.
    let (base_r, base_m, _) = MaterialClass::RoughStone.base_pbr();
    let (_, _, orm) = procedural_roughness_rgba(&wall, base_r, base_m, MaterialClass::RoughStone);
    let (mut mortar_r, mut brick_r, mut nm, mut nb) = (0.0, 0.0, 0.0, 0.0);
    for y in 0..64u32 {
        for x in 0..64u32 {
            let r = f32::from(orm[((y * 64 + x) * 4 + 1) as usize]) / 255.0;
            if is_mortar(x, y) {
                mortar_r += r;
                nm += 1.0;
            } else {
                brick_r += r;
                nb += 1.0;
            }
        }
    }
    assert!(
        mortar_r / nm > brick_r / nb + 0.02,
        "mortar roughness {} should exceed brick roughness {}",
        mortar_r / nm,
        brick_r / nb
    );
}

#[test]
fn procedural_cavity_ao_in_orm_red_channel_darkens_crevices() {
    let wall = make_brick_wall();
    let is_mortar = |x: u32, y: u32| {
        let row = y / 16;
        let shift = if row.is_multiple_of(2) { 0 } else { 16 };
        y % 16 < 2 || (x + shift) % 32 < 2
    };

    // Cavity AO lives in the ORM `R` channel.
    let orm_ao = |img: &RgbaImage, class: MaterialClass| -> Vec<u8> {
        let (base_r, base_m, _) = class.base_pbr();
        let (_, _, orm) = procedural_roughness_rgba(img, base_r, base_m, class);
        orm.as_chunks::<4>().0.iter().map(|px| px[0]).collect()
    };
    let ao_bytes = orm_ao(&wall, MaterialClass::RoughStone);
    assert_eq!(ao_bytes.len(), 64 * 64);
    for &b in &ao_bytes {
        assert!(b >= 114, "cavity AO must not crush crevices to black: {b}");
    }

    let (mut mortar_ao, mut brick_ao, mut nm, mut nb) = (0.0, 0.0, 0.0, 0.0);
    for y in 0..64u32 {
        for x in 0..64u32 {
            let v = f32::from(ao_bytes[(y * 64 + x) as usize]);
            if is_mortar(x, y) {
                mortar_ao += v;
                nm += 1.0;
            } else {
                brick_ao += v;
                nb += 1.0;
            }
        }
    }
    assert!(
        brick_ao / nb - mortar_ao / nm > 20.0,
        "mortar AO {} should be visibly darker than brick AO {}",
        mortar_ao / nm,
        brick_ao / nb
    );

    // Flat surfaces and smooth glass must stay fully unoccluded (255).
    let flat = RgbaImage::from_pixel(16, 16, Rgba([128, 128, 128, 255]));
    assert!(
        orm_ao(&flat, MaterialClass::RoughStone)
            .iter()
            .all(|&v| v == 255)
    );
    assert!(
        orm_ao(&wall, MaterialClass::Glass)
            .iter()
            .all(|&v| v == 255)
    );
}

#[test]
fn compose_metallic_roughness_sidecars_handles_independent_m_r_and_orm() {
    let wall = make_brick_wall();
    let (pw, ph, proc_orm) = procedural_roughness_rgba(&wall, 0.72, 0.0, MaterialClass::RoughStone);

    // (a) Independent `_m` alone keeps procedural AO/roughness and writes metallic into B.
    let m_only = RgbaImage::from_pixel(8, 8, Rgba([220, 220, 220, 255]));
    let composed_m = compose_metallic_roughness_sidecars(
        None,
        None,
        Some(&m_only),
        None,
        Some((pw, ph, &proc_orm)),
        0.72,
        0.0,
    );
    assert_eq!(composed_m.dimensions(), (8, 8));
    assert!(composed_m.pixels().all(|p| p[2] == 220 && p[3] == 255));
    assert!(composed_m.pixels().all(|p| p[1] >= 120));

    // (b) Independent `_r` alone writes roughness into G and keeps procedural/fallback metallic.
    let r_only = RgbaImage::from_pixel(4, 4, Rgba([96, 96, 96, 255]));
    let composed_r_dielectric =
        compose_metallic_roughness_sidecars(None, Some(&r_only), None, None, None, 0.72, 0.0);
    assert_eq!(composed_r_dielectric.get_pixel(0, 0).0, [255, 96, 0, 255]);

    let (_, _, metal_proc) = procedural_roughness_rgba(&wall, 0.35, 0.85, MaterialClass::BareMetal);
    let composed_r_metal = compose_metallic_roughness_sidecars(
        None,
        Some(&r_only),
        None,
        None,
        Some((pw, ph, &metal_proc)),
        0.35,
        0.85,
    );
    assert_eq!(composed_r_metal.get_pixel(0, 0).0[1], 96);
    assert!(composed_r_metal.get_pixel(0, 0).0[2] > 150);

    // (c) Packed `_orm` preserves R=AO, G=Roughness, B=Metallic; explicit `_m` overrides B.
    let orm = RgbaImage::from_pixel(4, 4, Rgba([180, 140, 30, 128]));
    let composed_orm =
        compose_metallic_roughness_sidecars(Some(&orm), None, None, None, None, 0.7, 0.0);
    assert_eq!(composed_orm.get_pixel(0, 0).0, [180, 140, 30, 255]);

    let composed_orm_override =
        compose_metallic_roughness_sidecars(Some(&orm), None, Some(&m_only), None, None, 0.7, 0.0);
    assert_eq!(
        composed_orm_override.get_pixel(0, 0).0,
        [180, 140, 220, 255]
    );
}
