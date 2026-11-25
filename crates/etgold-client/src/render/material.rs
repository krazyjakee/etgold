//! `Q3EnhancedMaterial` (`ExtendedMaterial<StandardMaterial, Q3EnhancedExtension>`),
//! automatic `PbrSurfaceHint` mapping, CPU procedural Sobel normal/roughness generation,
//! and per-frame animated shader uniform updates.

use bevy::asset::{RenderAssetUsages, uuid_handle};
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::pbr::{ExtendedMaterial, MaterialExtension};
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, Extent3d, Face, ShaderType, TextureDimension, TextureFormat,
};
use bevy::shader::ShaderRef;
use etgold_shader::{
    AlphaFunc, CullMode, MapSource, RgbGen, ShaderDef, ShaderStage, SurfaceParms, TcMod,
};

use super::presets::RenderSettings;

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
    /// `x`: wave base, `y`: wave amplitude, `z`: wave phase, `w`: wave frequency.
    pub wave_params: Vec4,
    /// `xyz`: water tint RGB, `w`: Fresnel reflection strength.
    pub water_tint: Vec4,
    /// `x`: elapsed seconds, `y`: lightmap exposure multiplier, `z`: water quality (`0..1`),
    /// `w`: emissive pulse boost.
    pub runtime: Vec4,
    /// Feature bitmask (`Q3_FLAG_*`).
    pub flags: u32,
    /// Numeric Quake 3 draw sort key (`SortKey::as_f32`).
    pub sort_key: f32,
    /// 16-byte alignment padding.
    pub _pad0: f32,
    /// 16-byte alignment padding.
    pub _pad1: f32,
}

impl Default for Q3EnhancedUniform {
    fn default() -> Self {
        Self {
            tc_mod_a: Vec4::ZERO,
            tc_mod_b: Vec4::new(0.0, 0.0, 1.0, 1.0),
            wave_params: Vec4::new(1.0, 0.0, 0.0, 0.0),
            water_tint: Vec4::new(0.42, 0.66, 0.78, 0.90),
            runtime: Vec4::new(0.0, 1.1, 0.55, 1.0),
            flags: 0,
            sort_key: 3.0,
            _pad0: 0.0,
            _pad1: 0.0,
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
    }
}

/// Bevy [`MaterialExtension`] extending [`StandardMaterial`] with Quake 3 / W:ET shader effects.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct Q3EnhancedExtension {
    /// Uniform parameters controlling `tcMod`, waves, lightmap balance, and reflective water.
    #[uniform(100)]
    pub params: Q3EnhancedUniform,
}

impl MaterialExtension for Q3EnhancedExtension {
    fn fragment_shader() -> ShaderRef {
        Q3_ENHANCED_SHADER_HANDLE.into()
    }

    fn deferred_fragment_shader() -> ShaderRef {
        Q3_ENHANCED_SHADER_HANDLE.into()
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

/// Derive a Bevy [`AlphaMode`] from a compiled Quake 3 / W:ET [`ShaderDef`].
#[must_use]
pub fn map_alpha_mode(shader: &ShaderDef) -> AlphaMode {
    // Prefer the first non-lightmap stage when classifying transparency.
    let primary_stage = shader
        .stages
        .iter()
        .find(|s| !matches!(s.map, Some(MapSource::Lightmap)));

    if let Some(stage) = primary_stage {
        if let Some(alpha_func) = stage.alpha_func {
            return match alpha_func {
                AlphaFunc::Gt0 => AlphaMode::Mask(0.05),
                AlphaFunc::Ge128 | AlphaFunc::Lt128 => AlphaMode::Mask(0.5),
            };
        }

        if matches!(stage.map, Some(MapSource::ImplicitMask(_))) {
            return AlphaMode::Mask(0.5);
        }

        if let Some(blend) = stage.blend_func {
            if blend.is_additive() {
                return AlphaMode::Add;
            }
            if blend.is_translucent() && !blend.is_filter() {
                return AlphaMode::Blend;
            }
        }

        if matches!(stage.map, Some(MapSource::ImplicitBlend(_))) {
            return AlphaMode::Blend;
        }
    }

    if shader.pbr_hint.is_water
        || shader.pbr_hint.is_glass
        || shader.surface_parms.contains(SurfaceParms::TRANSLUCENT)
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
        // Subtle ordering hint for decals / banners / translucent layers.
        ((key - 3.0) * 0.25).clamp(0.0, 4.0)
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

/// Build the [`Q3EnhancedUniform`] from a [`ShaderDef`] and active [`RenderSettings`].
#[must_use]
pub fn extract_q3_uniform(
    shader: &ShaderDef,
    has_lightmap: bool,
    settings: &RenderSettings,
) -> Q3EnhancedUniform {
    let mut u = Q3EnhancedUniform {
        runtime: Vec4::new(
            0.0,
            settings.lightmap_exposure(),
            settings.water_quality(),
            1.0,
        ),
        sort_key: shader.sort.as_f32(),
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
        for tc_mod in &stage.tc_mods {
            match *tc_mod {
                TcMod::Scroll { s, t } => {
                    u.tc_mod_a.x += s;
                    u.tc_mod_a.y += t;
                }
                TcMod::Rotate(deg_per_sec) => {
                    u.tc_mod_a.z += deg_per_sec.to_radians();
                }
                TcMod::Turb {
                    amplitude,
                    phase,
                    freq,
                    ..
                } => {
                    u.tc_mod_a.w = amplitude;
                    u.tc_mod_b.x = freq;
                    u.tc_mod_b.y = phase;
                    u.flags |= Q3_FLAG_HAS_TC_TURB;
                }
                TcMod::Scale { s, t } => {
                    u.tc_mod_b.z *= s;
                    u.tc_mod_b.w *= t;
                }
                _ => {}
            }
        }

        if let RgbGen::Wave(wave) = stage.rgb_gen {
            u.wave_params = Vec4::new(wave.base, wave.amplitude, wave.phase, wave.freq);
            u.flags |= Q3_FLAG_HAS_WAVE_RGB;
        }
    }

    // Give water a gentle default scroll/turbulence if the stock shader did not specify tcMod.
    if shader.pbr_hint.is_water
        && (u.flags & Q3_FLAG_HAS_TC_TURB) == 0
        && u.tc_mod_a.x.abs() < 1e-6
        && u.tc_mod_a.y.abs() < 1e-6
    {
        u.tc_mod_a.x = 0.03;
        u.tc_mod_a.y = 0.02;
    }

    u
}

/// Parameters bundled for constructing a [`Q3EnhancedMaterial`].
pub struct Q3MaterialBuildInputs<'a> {
    pub shader: &'a ShaderDef,
    pub diffuse_texture: Handle<Image>,
    pub normal_texture: Option<Handle<Image>>,
    pub roughness_texture: Option<Handle<Image>>,
    pub has_lightmap: bool,
    pub settings: &'a RenderSettings,
}

/// Assemble a complete [`Q3EnhancedMaterial`] combining Bevy [`StandardMaterial`] PBR properties
/// derived from [`etgold_shader::PbrSurfaceHint`] with [`Q3EnhancedExtension`].
#[must_use]
pub fn build_q3_enhanced_material(inputs: Q3MaterialBuildInputs<'_>) -> Q3EnhancedMaterial {
    let hint = inputs.shader.pbr_hint;
    let (cull_mode, double_sided) = map_cull_mode(inputs.shader.cull);
    let alpha_mode = map_alpha_mode(inputs.shader);
    let depth_bias = depth_bias_from_shader(inputs.shader);

    let base_color = if hint.is_water {
        Color::srgba(0.85, 0.95, 1.0, 0.72)
    } else if hint.is_glass {
        Color::srgba(0.92, 0.96, 1.0, 0.38)
    } else {
        Color::WHITE
    };

    let (emissive, emissive_texture) = if hint.is_emissive {
        let strength = inputs
            .shader
            .surface_light
            .map(|v| (v / 250.0).clamp(0.8, 4.5))
            .unwrap_or(1.6);
        (
            LinearRgba::rgb(strength, strength * 0.92, strength * 0.80),
            Some(inputs.diffuse_texture.clone()),
        )
    } else {
        (LinearRgba::BLACK, None)
    };

    // When a roughness/metallic texture is attached, Bevy multiplies scalar * texel.
    // Set scalar roughness/metallic to 1.0 when the procedural map already bakes them,
    // or use the direct hint values when no roughness map is present.
    let (perceptual_roughness, metallic) = if inputs.roughness_texture.is_some() {
        (1.0, if hint.metallic > 0.01 { 1.0 } else { 0.0 })
    } else {
        (
            hint.roughness.clamp(0.089, 1.0),
            hint.metallic.clamp(0.0, 1.0),
        )
    };

    let base = StandardMaterial {
        base_color,
        base_color_texture: Some(inputs.diffuse_texture),
        emissive,
        emissive_texture,
        perceptual_roughness,
        metallic,
        metallic_roughness_texture: inputs.roughness_texture,
        reflectance: hint.reflectance.clamp(0.0, 1.0),
        normal_map_texture: inputs.normal_texture,
        cull_mode,
        double_sided,
        alpha_mode,
        depth_bias,
        lightmap_exposure: inputs.settings.lightmap_exposure(),
        fog_enabled: !inputs.shader.no_fog,
        ..default()
    };

    let extension = Q3EnhancedExtension {
        params: extract_q3_uniform(inputs.shader, inputs.has_lightmap, inputs.settings),
    };

    ExtendedMaterial { base, extension }
}

/// Generate a fast CPU procedural tangent-space normal map from a diffuse [`image::RgbaImage`]
/// using a seamless-wrapping 3×3 Sobel gradient kernel.
///
/// Output format is linear `TextureFormat::Rgba8Unorm` (OpenGL/Bevy `+Y` up normal convention)
/// with repeating linear filtering.
#[must_use]
pub fn generate_procedural_normal_map(diffuse: &image::RgbaImage) -> Image {
    let width = diffuse.width().max(1);
    let height = diffuse.height().max(1);
    let w = width as usize;
    let h = height as usize;

    // Precompute perceptual luminance buffer once.
    let mut luma = vec![0.0_f32; w * h];
    for (idx, px) in diffuse.pixels().enumerate() {
        luma[idx] =
            (0.2126 * f32::from(px[0]) + 0.7152 * f32::from(px[1]) + 0.0722 * f32::from(px[2]))
                / 255.0;
    }

    let sample = |x: isize, y: isize| -> f32 {
        let sx = x.rem_euclid(w as isize) as usize;
        let sy = y.rem_euclid(h as isize) as usize;
        luma[sy * w + sx]
    };

    // Tuned Sobel strength giving crisp brick/stone/metal relief without harsh aliasing.
    const STRENGTH: f32 = 2.4;
    let mut out = vec![0_u8; w * h * 4];

    for y in 0..h {
        let yi = y as isize;
        for x in 0..w {
            let xi = x as isize;

            let tl = sample(xi - 1, yi - 1);
            let tc = sample(xi, yi - 1);
            let tr = sample(xi + 1, yi - 1);
            let ml = sample(xi - 1, yi);
            let mr = sample(xi + 1, yi);
            let bl = sample(xi - 1, yi + 1);
            let bc = sample(xi, yi + 1);
            let br = sample(xi + 1, yi + 1);

            let gx = (tr + 2.0 * mr + br) - (tl + 2.0 * ml + bl);
            let gy = (bl + 2.0 * bc + br) - (tl + 2.0 * tc + tr);

            let nx = -gx * STRENGTH;
            let ny = -gy * STRENGTH;
            let nz = 1.0_f32;
            let inv_len = 1.0 / (nx * nx + ny * ny + nz * nz).sqrt();

            let base = (y * w + x) * 4;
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

    let mut image = Image::new(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        out,
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::default(),
    );
    image.sampler = repeating_linear_sampler("q3_procedural_normal");
    image
}

/// Generate a procedural glTF/Bevy-compatible metallic-roughness map (`G = roughness`, `B = metallic`)
/// derived from diffuse luminance variation and a base [`etgold_shader::PbrSurfaceHint`].
#[must_use]
pub fn generate_procedural_roughness_map(
    diffuse: &image::RgbaImage,
    base_roughness: f32,
    metallic: f32,
) -> Image {
    let width = diffuse.width().max(1);
    let height = diffuse.height().max(1);
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0_u8; w * h * 4];
    let metal_byte = (metallic.clamp(0.0, 1.0) * 255.0).round() as u8;

    for (idx, px) in diffuse.pixels().enumerate() {
        let luma =
            (0.2126 * f32::from(px[0]) + 0.7152 * f32::from(px[1]) + 0.0722 * f32::from(px[2]))
                / 255.0;
        // Darker crevices become slightly rougher; brighter worn areas slightly smoother.
        let delta = (0.5 - luma) * 0.22;
        let rough = (base_roughness + delta).clamp(0.089, 1.0);
        let rough_byte = (rough * 255.0).round().clamp(0.0, 255.0) as u8;

        let base = idx * 4;
        out[base] = 255;
        out[base + 1] = rough_byte;
        out[base + 2] = metal_byte;
        out[base + 3] = 255;
    }

    let mut image = Image::new(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        out,
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::default(),
    );
    image.sampler = repeating_linear_sampler("q3_procedural_roughness");
    image
}

/// Repeating trilinear sampler used for tiled world textures and procedural PBR maps.
#[must_use]
pub fn repeating_linear_sampler(label: &str) -> ImageSampler {
    ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some(label.to_owned()),
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        address_mode_w: ImageAddressMode::Repeat,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        anisotropy_clamp: 8,
        ..Default::default()
    })
}

/// Clamped linear sampler used for `clampMap` shader stages.
#[must_use]
pub fn clamped_linear_sampler(label: &str) -> ImageSampler {
    ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some(label.to_owned()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        ..Default::default()
    })
}

/// Per-frame system updating elapsed time for animated `Q3EnhancedMaterial` shaders (`tcMod`,
/// waves, reflective water) and synchronizing preset exposure/water-quality changes live.
pub fn update_q3_materials_system(
    time: Res<Time>,
    settings: Res<RenderSettings>,
    mut materials: ResMut<Assets<Q3EnhancedMaterial>>,
) {
    let elapsed = time.elapsed_secs();
    let settings_changed = settings.is_changed();
    let lightmap_exposure = settings.lightmap_exposure();
    let water_quality = settings.water_quality();

    for (_, material) in materials.iter_mut() {
        let animated = material.extension.params.is_animated();
        if !animated && !settings_changed {
            continue;
        }
        if animated {
            material.extension.params.runtime.x = elapsed;
        }
        if settings_changed {
            material.extension.params.runtime.y = lightmap_exposure;
            material.extension.params.runtime.z = water_quality;
            material.base.lightmap_exposure = lightmap_exposure;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_shader::{ShaderLibrary, WaveForm, WaveFunc};
    use image::{Rgba, RgbaImage};

    #[test]
    fn procedural_normal_map_of_flat_image_is_unit_z_up() {
        let flat = RgbaImage::from_pixel(8, 8, Rgba([128, 128, 128, 255]));
        let normal_img = generate_procedural_normal_map(&flat);
        assert_eq!(normal_img.texture_descriptor.size.width, 8);
        assert_eq!(normal_img.texture_descriptor.size.height, 8);
        assert_eq!(
            normal_img.texture_descriptor.format,
            TextureFormat::Rgba8Unorm
        );

        let data = normal_img.data.as_ref().expect("normal map pixel buffer");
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
        let normal_img = generate_procedural_normal_map(&step);
        let data = normal_img.data.as_ref().expect("normal map data");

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
        let mr = generate_procedural_roughness_map(&img, 0.4, 0.85);
        assert_eq!(mr.texture_descriptor.format, TextureFormat::Rgba8Unorm);
        let data = mr.data.as_ref().expect("mr pixel data");
        // Green channel = roughness, Blue channel = metallic (~217).
        assert!(data[1] > 20 && data[1] < 200);
        assert!((i16::from(data[2]) - 217).abs() <= 2);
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
            "#,
        );

        let fence = lib.get("textures/test/fence").expect("fence shader");
        assert_eq!(map_alpha_mode(fence), AlphaMode::Mask(0.5));

        let water = lib.get("textures/test/water_pool").expect("water shader");
        assert_eq!(map_alpha_mode(water), AlphaMode::Blend);

        let settings = RenderSettings::default();
        let u = extract_q3_uniform(water, true, &settings);
        assert_ne!(u.flags & Q3_FLAG_IS_WATER, 0);
        assert_ne!(u.flags & Q3_FLAG_HAS_TC_TURB, 0);
        assert_ne!(u.flags & Q3_FLAG_HAS_WAVE_RGB, 0);
        assert_ne!(u.flags & Q3_FLAG_HAS_LIGHTMAP, 0);
        assert!(u.is_animated());
        assert!((u.tc_mod_a.x - 0.05).abs() < 1e-5);
        assert_eq!(
            u.wave_params,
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
}
