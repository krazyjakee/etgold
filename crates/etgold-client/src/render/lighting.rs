//! Hybrid Lighting Pipeline: baked IBSP v47 HDR lightmaps, volumetric lightgrid sampling,
//! real-time directional sun with Cascaded Shadow Maps, and budgeted static point lights.

use bevy::asset::RenderAssetUsages;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::light::{CascadeShadowConfigBuilder, DirectionalLightShadowMap};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat};
use etgold_bsp::{BspEntity, BspLightmap, BspMap, LIGHTMAP_HEIGHT, LIGHTMAP_WIDTH};
use etgold_shader::{ShaderLibrary, SunLightDef};
use etgold_vfs::Vfs;
use image::{ImageFormat, RgbaImage};

use super::bsp_loader::LoadedMapAssets;
use super::coords::{bevy_to_et_pos, et_to_bevy_normal, et_to_bevy_pos};
use super::material::{
    Q3_EXP_DIR_LIGHTGRID, Q3_FLAG_FULLBRIGHT, Q3_FLAG_IS_EMISSIVE, Q3EnhancedMaterial,
};
use super::presets::RenderSettings;
use super::visual_lab::VisualLabConfig;

/// Default gamma-space lightmap / vertex-light overbright multiplier: ET:Legacy shifts lightmap
/// and vertex-colour bytes left by `r_mapOverBrightBits - tr.overbrightBits` (stock `2 - 0`)
/// in `R_ColorShiftLightingBytes`, i.e. `x4`, normalising by colour instead of saturating.
pub const DEFAULT_LIGHTMAP_OVERBRIGHT: f32 = 4.0;

/// Maximum number of static world point lights spawned from BSP entities at Ultra quality.
pub const MAX_STATIC_POINT_LIGHTS: usize = 32;

/// Marker component for all entities spawned as part of the currently loaded map so they can
/// be cleanly despawned on map change.
#[derive(Component, Debug, Clone, Copy, Default)]
pub struct MapEntity;

/// Component attached to the map's primary directional sun light storing its calibrated base
/// illuminance for live preset scaling.
#[derive(Component, Debug, Clone, Copy)]
pub struct MapSunLight {
    /// Calibrated base illuminance in lux before preset multiplier.
    pub base_illuminance: f32,
}

/// Component attached to static world atmospheric point lights with their priority budget rank.
#[derive(Component, Debug, Clone, Copy)]
pub struct MapPointLight {
    /// Priority rank (`0` = highest priority); hidden when `budget_rank >= preset.max_point_lights`.
    pub budget_rank: usize,
    /// True when sourced from a fire/flame/torch/campfire entity (eligible for Visual Lab flicker, `#191`).
    pub is_fire: bool,
    /// Unmodulated base luminous power in lumens.
    pub base_intensity: f32,
    /// Unmodulated base light colour.
    pub base_color: Color,
    /// Deterministic per-entity phase offset for organic flame flicker.
    pub flicker_phase: f32,
}

/// Convert a single gamma-encoded Quake 3 lightmap / vertex-light RGB8 texel into linear RGB.
///
/// Mirrors ET:Legacy `R_ColorShiftLightingBytes`: the byte colour is scaled by
/// `overbright_scale` **in gamma space** (stock `x4`) and, when a channel overflows 255, the
/// whole colour is normalised by its maximum (hue preserved, never saturated to white). The
/// result is then linearised, so `texture_linear * light_linear` reproduces ET's gamma-space
/// `texture * lightmap` modulation exactly (up to the 2.2 power approximation of sRGB). A unit
/// material exposure therefore matches the stock renderer; values never exceed `1.0`.
#[inline]
#[must_use]
pub fn lightmap_texel_to_linear_hdr(rgb: [u8; 3], overbright_scale: f32) -> [f32; 3] {
    let scale = overbright_scale.max(0.0);
    let mut c = [
        f32::from(rgb[0]) * scale,
        f32::from(rgb[1]) * scale,
        f32::from(rgb[2]) * scale,
    ];
    let max = c[0].max(c[1]).max(c[2]);
    if max > 255.0 {
        let norm = 255.0 / max;
        for v in &mut c {
            *v *= norm;
        }
    }
    c.map(|v| (v / 255.0).clamp(0.0, 1.0).powf(2.2))
}

/// Encode an IEEE 754 `f32` into an IEEE 754 binary16 (`f16`) bit pattern for `Rgba16Float`
/// GPU textures without requiring an external crate.
#[must_use]
pub fn f32_to_f16_bits(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mantissa = bits & 0x007F_FFFF;

    if exp == 255 {
        // Inf or NaN
        return if mantissa == 0 {
            sign | 0x7C00
        } else {
            sign | 0x7E00 | ((mantissa >> 13) as u16).max(1)
        };
    }

    let unbiased = exp - 127;
    if unbiased > 15 {
        // Overflow -> clamp to max finite f16 (65504.0) to avoid HDR infinities in lightmaps.
        return sign | 0x7BFF;
    }
    if unbiased < -14 {
        // Subnormal or underflow to zero.
        if unbiased < -24 {
            return sign;
        }
        let full_mantissa = mantissa | 0x0080_0000;
        let shift = (-14 - unbiased) as u32 + 13;
        let sub = (full_mantissa >> shift) as u16;
        return sign | sub;
    }

    let half_exp = ((unbiased + 15) as u16) << 10;
    let half_mantissa = (mantissa >> 13) as u16;
    // Round-to-nearest-even for the truncated lower 13 bits.
    let round_bit = (mantissa >> 12) & 1;
    let sticky = mantissa & 0x0FFF;
    let rounded = if round_bit == 1 && (sticky != 0 || (half_mantissa & 1) == 1) {
        (half_exp | half_mantissa).wrapping_add(1)
    } else {
        half_exp | half_mantissa
    };
    sign | rounded
}

/// Decode a single 128×128 IBSP v47 RGB8 [`BspLightmap`] slab into a filterable linear HDR
/// `Rgba16Float` Bevy [`Image`] with linear clamp-to-edge sampling.
#[must_use]
pub fn decode_bsp_lightmap(lightmap: &BspLightmap, overbright_scale: f32) -> Image {
    let pixel_count = LIGHTMAP_WIDTH * LIGHTMAP_HEIGHT;
    let mut bytes = Vec::with_capacity(pixel_count * 8);
    let one_f16 = f32_to_f16_bits(1.0).to_le_bytes();

    for idx in 0..pixel_count {
        let base = idx * 3;
        let rgb = if base + 3 <= lightmap.data.len() {
            [
                lightmap.data[base],
                lightmap.data[base + 1],
                lightmap.data[base + 2],
            ]
        } else {
            [255, 255, 255]
        };

        let linear = lightmap_texel_to_linear_hdr(rgb, overbright_scale);
        bytes.extend_from_slice(&f32_to_f16_bits(linear[0]).to_le_bytes());
        bytes.extend_from_slice(&f32_to_f16_bits(linear[1]).to_le_bytes());
        bytes.extend_from_slice(&f32_to_f16_bits(linear[2]).to_le_bytes());
        bytes.extend_from_slice(&one_f16);
    }

    let mut image = Image::new(
        Extent3d {
            width: LIGHTMAP_WIDTH as u32,
            height: LIGHTMAP_HEIGHT as u32,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        bytes,
        TextureFormat::Rgba16Float,
        RenderAssetUsages::default(),
    );
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some("bsp_lightmap_sampler".to_owned()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        ..Default::default()
    });
    image
}

/// Decode an arbitrary-resolution RGB/RGBA external lightmap image (such as W:ET's
/// `maps/<map>/lm_0000.tga` 512×512 lightmaps) into a linear HDR `Rgba16Float` Bevy [`Image`].
#[must_use]
pub fn decode_rgba_lightmap(rgba: &RgbaImage, overbright_scale: f32) -> Image {
    let width = rgba.width().max(1);
    let height = rgba.height().max(1);
    let mut bytes = Vec::with_capacity((width * height * 8) as usize);
    let one_f16 = f32_to_f16_bits(1.0).to_le_bytes();

    for px in rgba.pixels() {
        let linear = lightmap_texel_to_linear_hdr([px[0], px[1], px[2]], overbright_scale);
        bytes.extend_from_slice(&f32_to_f16_bits(linear[0]).to_le_bytes());
        bytes.extend_from_slice(&f32_to_f16_bits(linear[1]).to_le_bytes());
        bytes.extend_from_slice(&f32_to_f16_bits(linear[2]).to_le_bytes());
        bytes.extend_from_slice(&one_f16);
    }

    let mut image = Image::new(
        Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        bytes,
        TextureFormat::Rgba16Float,
        RenderAssetUsages::default(),
    );
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some("bsp_external_lightmap_sampler".to_owned()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        ..Default::default()
    });
    image
}

/// Decode all internal 128×128 lightmap slabs from a [`BspMap`] into GPU-ready Bevy [`Image`] handles.
pub fn decode_all_bsp_lightmaps(
    bsp: &BspMap,
    images: &mut Assets<Image>,
    overbright_scale: f32,
) -> Vec<Handle<Image>> {
    bsp.lightmaps
        .iter()
        .map(|lm| images.add(decode_bsp_lightmap(lm, overbright_scale)))
        .collect()
}

/// Decode either embedded IBSP lightmap slabs or W:ET external lightmaps (`maps/<map>/lm_0000.tga`…).
pub fn decode_all_map_lightmaps(
    bsp: &BspMap,
    vfs: &Vfs,
    map_name: &str,
    images: &mut Assets<Image>,
    overbright_scale: f32,
) -> Vec<Handle<Image>> {
    if !bsp.lightmaps.is_empty() {
        return decode_all_bsp_lightmaps(bsp, images, overbright_scale);
    }

    let max_lm = bsp
        .faces
        .iter()
        .filter_map(|f| usize::try_from(f.lightmap_num).ok())
        .max();
    let Some(max_idx) = max_lm else {
        return Vec::new();
    };

    let normalized = map_name.trim().replace('\\', "/");
    let stem = normalized
        .strip_prefix("maps/")
        .unwrap_or(&normalized)
        .strip_suffix(".bsp")
        .unwrap_or(normalized.strip_prefix("maps/").unwrap_or(&normalized));

    let mut handles = Vec::with_capacity(max_idx + 1);
    for idx in 0..=max_idx {
        let mut decoded = None;
        for (ext, fmt) in [
            ("tga", ImageFormat::Tga),
            ("jpg", ImageFormat::Jpeg),
            ("png", ImageFormat::Png),
        ] {
            let path = format!("maps/{stem}/lm_{idx:04}.{ext}");
            if let Ok(bytes) = vfs.read_bytes(&path)
                && let Ok(img) = image::load_from_memory_with_format(&bytes, fmt)
                    .or_else(|_| image::load_from_memory(&bytes))
            {
                decoded = Some(img.to_rgba8());
                break;
            }
        }
        if let Some(rgba) = decoded {
            handles.push(images.add(decode_rgba_lightmap(&rgba, overbright_scale)));
        } else {
            break;
        }
    }

    handles
}

#[inline]
fn lightgrid_sample_to_color(ambient: glam::Vec3, directed: glam::Vec3) -> Color {
    let combined = ambient + directed * 0.5;
    if combined.length_squared() <= 1e-6 {
        return Color::srgb(0.35, 0.35, 0.35);
    }

    Color::srgb(
        combined.x.clamp(0.0, 1.0),
        combined.y.clamp(0.0, 1.0),
        combined.z.clamp(0.0, 1.0),
    )
}

/// Sample the BSP volumetric lightgrid at a native id Tech 3 Z-up position (`et_pos`)
/// and return a Bevy [`Color`] for lighting dynamic entities, weapons, and player models.
#[must_use]
pub fn sample_lightgrid_color(bsp: &BspMap, et_pos: glam::Vec3) -> Color {
    if bsp.light_grid.is_empty() {
        return Color::srgb(0.65, 0.65, 0.65);
    }

    let sample = bsp.sample_lightgrid(et_pos);
    lightgrid_sample_to_color(sample.ambient, sample.directed)
}

/// Sample the BSP volumetric lightgrid at a Bevy Y-up world position, returning both the
/// combined tint [`Color`] and primary incoming light direction in Bevy Y-up space.
#[must_use]
pub fn sample_lightgrid_bevy(bsp: &BspMap, bevy_pos: Vec3) -> (Color, Vec3) {
    if bsp.light_grid.is_empty() {
        return (Color::srgb(0.65, 0.65, 0.65), Vec3::Y);
    }
    let et_pos = bevy_to_et_pos(bevy_pos);
    let sample = bsp.sample_lightgrid(et_pos);
    let color = lightgrid_sample_to_color(sample.ambient, sample.directed);
    let dir_bevy = et_to_bevy_normal(sample.direction);
    let safe_dir = if dir_bevy.length_squared() > 1e-6 {
        dir_bevy
    } else {
        Vec3::Y
    };
    (color, safe_dir)
}

/// Minimum sRGB floor applied to dynamic lightgrid shading so indoor models retain readable
/// silhouette while still contrasting strongly with sunlit outdoor lightgrid cells.
const LIGHTGRID_MIN_FLOOR: f32 = 0.22;

/// Sample the BSP volumetric lightgrid at a native ET Z-up position and return a calibrated
/// multiplicative tint [`Color`] suitable for modulating dynamic models alongside real-time
/// sun and point lights.
#[must_use]
pub fn lightgrid_et_tint(bsp: &BspMap, et_pos: glam::Vec3) -> Color {
    let raw = sample_lightgrid_color(bsp, et_pos).to_srgba();
    Color::srgb(
        raw.red.clamp(LIGHTGRID_MIN_FLOOR, 1.0),
        raw.green.clamp(LIGHTGRID_MIN_FLOOR, 1.0),
        raw.blue.clamp(LIGHTGRID_MIN_FLOOR, 1.0),
    )
}

/// Sample the BSP volumetric lightgrid at an ET Z-up position and return directional shading
/// `(ambient_linear, directed_linear, dir_bevy)` for Visual Lab (`#189`).
///
/// Returns `None` when the map has no lightgrid lump so callers fall back cleanly to flat tint.
/// Guards against degenerate/NaN lightgrid directions and enforces `LIGHTGRID_MIN_FLOOR`.
#[must_use]
pub fn sample_lightgrid_directional_et(
    bsp: &BspMap,
    et_pos: glam::Vec3,
) -> Option<(Vec3, Vec3, Vec3)> {
    if bsp.light_grid.is_empty() {
        return None;
    }
    let sample = bsp.sample_lightgrid(et_pos);
    let to_lin = |v: glam::Vec3, floor: f32| -> Vec3 {
        let s = Color::srgb(
            v.x.clamp(floor, 1.0),
            v.y.clamp(floor, 1.0),
            v.z.clamp(floor, 1.0),
        )
        .to_linear();
        Vec3::new(s.red, s.green, s.blue)
    };
    let ambient = to_lin(sample.ambient, LIGHTGRID_MIN_FLOOR);
    let directed = to_lin(sample.directed, 0.0);
    let raw_dir = et_to_bevy_normal(sample.direction);
    let dir_bevy = if raw_dir.is_finite() && raw_dir.length_squared() > 1e-6 {
        raw_dir.normalize()
    } else {
        Vec3::Y
    };
    Some((ambient, directed, dir_bevy))
}

/// Sample the BSP volumetric lightgrid at a Bevy Y-up position and return a calibrated
/// multiplicative tint [`Color`] for dynamic entities, characters, weapons, and viewmodels.
#[must_use]
pub fn lightgrid_entity_tint(bsp: &BspMap, bevy_pos: Vec3) -> Color {
    lightgrid_et_tint(bsp, bevy_to_et_pos(bevy_pos))
}

/// Multiply two colors channel-wise in sRGB space (preserving `base`'s alpha).
#[must_use]
pub fn multiply_srgb_colors(base: Color, tint: Color) -> Color {
    let a = base.to_srgba();
    let b = tint.to_srgba();
    Color::srgba(
        (a.red * b.red).clamp(0.0, 1.0),
        (a.green * b.green).clamp(0.0, 1.0),
        (a.blue * b.blue).clamp(0.0, 1.0),
        a.alpha,
    )
}

/// Quantize a lightgrid tint to 5-bit per channel RGB (`0..=31`) to avoid redundant GPU material
/// uploads when a dynamic entity moves within a uniform lightgrid region.
#[must_use]
pub fn quantize_lightgrid_color(color: Color) -> [u8; 3] {
    let s = color.to_srgba();
    let q = |v: f32| (v.clamp(0.0, 1.0) * 31.0).round() as u8;
    [q(s.red), q(s.green), q(s.blue)]
}

/// Component attached to dynamic mesh entities that own a per-instance material handle and should
/// modulate their albedo tint from the loaded BSP volumetric lightgrid each frame.
#[derive(Component, Debug, Clone, Copy)]
pub struct LightgridLit {
    /// Original un-tinted material `base_color` before lightgrid modulation.
    pub base_tint: Color,
    /// Last applied quantized lightgrid RGB key (avoids unnecessary asset mutations).
    last_quantized: [u8; 3],
    /// Whether directional lightgrid mode (`#189`) was applied on the last update.
    last_directional: bool,
    /// Whether the lightgrid has been applied at least once.
    initialized: bool,
}

impl LightgridLit {
    /// Create a [`LightgridLit`] component preserving `base_tint`.
    #[must_use]
    pub const fn new(base_tint: Color) -> Self {
        Self {
            base_tint,
            last_quantized: [0; 3],
            last_directional: false,
            initialized: false,
        }
    }
}

impl Default for LightgridLit {
    fn default() -> Self {
        Self::new(Color::WHITE)
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_lightgrid_to_entity(
    bsp: &BspMap,
    global_tf: &GlobalTransform,
    lit: &mut LightgridLit,
    use_directional: bool,
    std_mat: Option<&MeshMaterial3d<StandardMaterial>>,
    q3_mat: Option<&MeshMaterial3d<Q3EnhancedMaterial>>,
    std_materials: &mut Assets<StandardMaterial>,
    q3_materials: &mut Assets<Q3EnhancedMaterial>,
) {
    let et_pos = bevy_to_et_pos(global_tf.translation());
    let tint = lightgrid_et_tint(bsp, et_pos);
    let quantized = quantize_lightgrid_color(tint);
    if lit.initialized && lit.last_quantized == quantized && lit.last_directional == use_directional
    {
        return;
    }
    lit.last_quantized = quantized;
    lit.last_directional = use_directional;
    lit.initialized = true;

    let dir_sample = use_directional
        .then(|| sample_lightgrid_directional_et(bsp, et_pos))
        .flatten();

    let final_color = multiply_srgb_colors(lit.base_tint, tint);
    if let Some(handle) = std_mat
        && let Some(mat_ref) = std_materials.get(&handle.0)
        && !mat_ref.unlit
        && mat_ref.alpha_mode != AlphaMode::Add
        && mat_ref.base_color != final_color
        && let Some(mut mat) = std_materials.get_mut(&handle.0)
    {
        mat.base_color = final_color;
    }
    if let Some(handle) = q3_mat
        && let Some(mat_ref) = q3_materials.get(&handle.0)
        && !mat_ref.base.unlit
        && mat_ref.base.alpha_mode != AlphaMode::Add
        && (mat_ref.extension.params.flags & (Q3_FLAG_FULLBRIGHT | Q3_FLAG_IS_EMISSIVE)) == 0
        && let Some(mut mat) = q3_materials.get_mut(&handle.0)
    {
        if let Some((amb, dir_col, dir_bevy)) = dir_sample {
            // Directional lightgrid shading in fragment shader (#189): keep base albedo un-tinted.
            mat.base.base_color = lit.base_tint;
            mat.extension.params.exp_info.x |= Q3_EXP_DIR_LIGHTGRID;
            mat.extension.params.exp_lg_ambient = Vec4::new(amb.x, amb.y, amb.z, 1.0);
            mat.extension.params.exp_lg_directed = Vec4::new(
                dir_col.x,
                dir_col.y,
                dir_col.z,
                mat.extension.params.exp_lg_directed.w,
            );
            mat.extension.params.exp_lg_dir = Vec4::new(dir_bevy.x, dir_bevy.y, dir_bevy.z, 0.0);
        } else {
            mat.extension.params.exp_info.x &= !Q3_EXP_DIR_LIGHTGRID;
            mat.extension.params.exp_lg_ambient.w = 0.0;
            if mat.base.base_color != final_color {
                mat.base.base_color = final_color;
            }
        }
    }
}

/// `PostUpdate` (after `TransformSystems::Propagate`): samples the loaded BSP volumetric
/// lightgrid at each moved or newly spawned [`LightgridLit`] entity's world position and
/// modulates its owned [`StandardMaterial`] or [`Q3EnhancedMaterial`] base color (or directional
/// lightgrid uniforms when Visual Lab `r_expDirLightgrid` is enabled, `#189`).
#[allow(clippy::type_complexity, clippy::too_many_arguments)]
pub fn update_dynamic_lightgrid_system(
    loaded_map: Res<LoadedMapAssets>,
    visual_lab: Option<Res<VisualLabConfig>>,
    settings: Option<Res<RenderSettings>>,
    mut std_materials: ResMut<Assets<StandardMaterial>>,
    mut q3_materials: ResMut<Assets<Q3EnhancedMaterial>>,
    mut queries: ParamSet<(
        Query<
            (
                &GlobalTransform,
                &mut LightgridLit,
                Option<&MeshMaterial3d<StandardMaterial>>,
                Option<&MeshMaterial3d<Q3EnhancedMaterial>>,
            ),
            Or<(Changed<GlobalTransform>, Added<LightgridLit>)>,
        >,
        Query<(
            &GlobalTransform,
            &mut LightgridLit,
            Option<&MeshMaterial3d<StandardMaterial>>,
            Option<&MeshMaterial3d<Q3EnhancedMaterial>>,
        )>,
    )>,
    mut last_dir_mode: Local<bool>,
) {
    let Some(bsp) = loaded_map.bsp.as_deref() else {
        return;
    };
    let preset = settings
        .as_deref()
        .map_or(super::presets::VisualPreset::Enhanced, |s| s.preset);
    let use_directional = visual_lab.as_deref().is_some_and(|cfg| {
        cfg.effective(preset, loaded_map.map_name.as_deref())
            .dir_lightgrid
    });
    let mode_changed = use_directional != *last_dir_mode;
    *last_dir_mode = use_directional;

    if loaded_map.is_changed() || mode_changed {
        for (global_tf, mut lit, std_mat, q3_mat) in &mut queries.p1() {
            apply_lightgrid_to_entity(
                bsp,
                global_tf,
                &mut lit,
                use_directional,
                std_mat,
                q3_mat,
                &mut std_materials,
                &mut q3_materials,
            );
        }
    } else {
        for (global_tf, mut lit, std_mat, q3_mat) in &mut queries.p0() {
            apply_lightgrid_to_entity(
                bsp,
                global_tf,
                &mut lit,
                use_directional,
                std_mat,
                q3_mat,
                &mut std_materials,
                &mut q3_materials,
            );
        }
    }
}

/// Locate the directional sun definition (`q3map_sun` / `q3map_sunExt`) for a [`BspMap`]
/// by inspecting sky shaders referenced by the map in [`ShaderLibrary`].
#[must_use]
pub fn find_map_sun_light(bsp: &BspMap, shaders: &ShaderLibrary) -> Option<SunLightDef> {
    // First pass: check shaders actually referenced by this BSP.
    for bsp_shader in &bsp.shaders {
        if let Some(def) = shaders.get(&bsp_shader.name)
            && def.is_sky()
            && let Some(sun) = def.sun_light
        {
            return Some(sun);
        }
    }

    // Second pass: check any referenced shader with a sun definition even if missing surfaceparm sky.
    for bsp_shader in &bsp.shaders {
        if let Some(def) = shaders.get(&bsp_shader.name)
            && let Some(sun) = def.sun_light
        {
            return Some(sun);
        }
    }

    None
}

/// Build a Bevy [`Transform`] whose forward direction (`-Z`) points along incoming sun rays
/// originating from `sun_dir_zup` (id Tech 3 vector pointing *toward* the sun).
#[must_use]
pub fn sun_transform_from_zup_dir(sun_dir_zup: glam::Vec3) -> Transform {
    let toward_sun = et_to_bevy_normal(sun_dir_zup);
    let dir = if toward_sun.length_squared() > 1e-6 {
        toward_sun
    } else {
        Vec3::new(0.4, 0.85, 0.35).normalize()
    };
    let up = if dir.y.abs() > 0.98 { Vec3::X } else { Vec3::Y };
    Transform::from_translation(dir * 100.0).looking_at(Vec3::ZERO, up)
}

/// Candidate static point light extracted from BSP entity definitions.
#[derive(Debug, Clone, Copy)]
struct StaticLightCandidate {
    origin_et: glam::Vec3,
    color_rgb: [f32; 3],
    radius_et: f32,
    priority: f32,
    is_fire: bool,
}

/// Scan `bsp.entities` for static world light emitters (`light`, `corona`, torches/fires)
/// and return up to `max_lights` prioritized candidates.
fn extract_static_point_lights(bsp: &BspMap, max_lights: usize) -> Vec<StaticLightCandidate> {
    let mut candidates = Vec::new();

    for ent in &bsp.entities {
        let Some(classname) = ent.classname() else {
            continue;
        };
        let Some(origin_et) = ent.origin() else {
            continue;
        };

        let lower = classname.to_ascii_lowercase();
        let is_explicit_light =
            lower == "light" || lower == "corona" || lower == "dlight" || lower == "lightjunior";
        let is_fire_or_lamp = lower.contains("fire")
            || lower.contains("flame")
            || lower.contains("torch")
            || lower.contains("campfire")
            || lower.contains("lamp");

        if !is_explicit_light && !is_fire_or_lamp {
            continue;
        }

        let raw_intensity = ent
            .get_f32("light")
            .or_else(|| ent.get_f32("_light"))
            .unwrap_or(if is_fire_or_lamp { 240.0 } else { 200.0 });
        if raw_intensity <= 1.0 {
            continue;
        }

        let color = parse_entity_light_color(ent, is_fire_or_lamp);
        let radius_et = (raw_intensity * 1.35).clamp(160.0, 768.0);
        // Prefer fire/coronas and brighter lights within our fixed pool budget.
        let bonus = if is_fire_or_lamp || lower == "corona" {
            1.5
        } else {
            1.0
        };

        let is_fire_only = lower.contains("fire")
            || lower.contains("flame")
            || lower.contains("torch")
            || lower.contains("campfire");
        candidates.push(StaticLightCandidate {
            origin_et,
            color_rgb: color,
            radius_et,
            priority: raw_intensity * bonus,
            is_fire: is_fire_only,
        });
    }

    candidates.sort_by(|a, b| b.priority.total_cmp(&a.priority));
    candidates.truncate(max_lights);
    candidates
}

fn parse_entity_light_color(ent: &BspEntity, warm_default: bool) -> [f32; 3] {
    if let Some(c) = ent.get_vec3("_color").or_else(|| ent.get_vec3("color")) {
        let max_c = c.x.max(c.y).max(c.z);
        if max_c > 1.0 {
            return [
                (c.x / max_c).clamp(0.0, 1.0),
                (c.y / max_c).clamp(0.0, 1.0),
                (c.z / max_c).clamp(0.0, 1.0),
            ];
        }
        return [
            c.x.clamp(0.0, 1.0),
            c.y.clamp(0.0, 1.0),
            c.z.clamp(0.0, 1.0),
        ];
    }

    if warm_default {
        [1.0, 0.68, 0.34]
    } else {
        [1.0, 0.93, 0.82]
    }
}

/// Spawn the complete hybrid lighting setup for a loaded [`BspMap`]:
/// - Calibrated real-time [`DirectionalLight`] with Cascaded Shadow Maps derived from `q3map_sun`
/// - Budgeted pool of subtle atmospheric [`PointLight`]s from BSP entities
/// - Updated [`GlobalAmbientLight`] and [`DirectionalLightShadowMap`]
///
/// Returns the list of spawned light entity IDs.
pub fn spawn_map_lighting(
    commands: &mut Commands,
    bsp: &BspMap,
    shaders: &ShaderLibrary,
    settings: &RenderSettings,
    ambient: &mut GlobalAmbientLight,
    shadow_map: &mut DirectionalLightShadowMap,
) -> Vec<Entity> {
    let profile = settings.profile();
    let mut spawned = Vec::new();

    ambient.color = Color::srgb(0.95, 0.91, 0.85);
    ambient.brightness = profile.ambient_brightness;
    ambient.affects_lightmapped_meshes = false;
    shadow_map.size = profile.shadow_map_size;

    // 1. Directional Sun Light with Cascaded Shadow Maps tuned for Quake-unit world scale.
    let (sun_color, base_illuminance, sun_transform) = match find_map_sun_light(bsp, shaders) {
        Some(sun) => {
            let max_c = sun.color.x.max(sun.color.y).max(sun.color.z).max(1e-4);
            let norm_c = if max_c > 1.0 {
                sun.color / max_c
            } else {
                sun.color
            };
            let color = Color::srgb(
                norm_c.x.clamp(0.0, 1.0),
                norm_c.y.clamp(0.0, 1.0),
                norm_c.z.clamp(0.0, 1.0),
            );
            // Calibrate hybrid illuminance gently around q3map_sun intensity so dynamic shadows
            // and PBR specular highlights pop without crushing baked lightmap shadow areas.
            let intensity_factor = (sun.intensity / 150.0).clamp(0.5, 2.0);
            let base_lux = 30_000.0 * intensity_factor;
            let transform = sun_transform_from_zup_dir(sun.sun_direction_zup());
            tracing::info!(
                yaw = sun.yaw_deg,
                pitch = sun.pitch_deg,
                intensity = sun.intensity,
                base_lux,
                "spawned map directional sun from q3map_sun"
            );
            (color, base_lux, transform)
        }
        None => {
            let default_dir = glam::Vec3::new(0.45, 0.35, 0.82).normalize();
            (
                Color::srgb(1.0, 0.96, 0.88),
                26_000.0,
                sun_transform_from_zup_dir(default_dir),
            )
        }
    };

    let cascade_config = CascadeShadowConfigBuilder {
        num_cascades: profile.cascade_count.max(1),
        minimum_distance: 4.0,
        first_cascade_far_bound: 384.0,
        maximum_distance: 4096.0,
        overlap_proportion: 0.2,
    }
    .build();

    let sun_entity = commands
        .spawn((
            Name::new("MapSunLight"),
            MapEntity,
            MapSunLight { base_illuminance },
            DirectionalLight {
                color: sun_color,
                illuminance: base_illuminance * profile.sun_illuminance_scale,
                shadow_maps_enabled: profile.directional_shadows,
                // Baked BSP lightmaps supply diffuse GI & baked shadows; keep real-time sun
                // driving specular highlights, dynamic models, and crisp CSM shadows without
                // double-darkening lightmapped worldspawn geometry.
                affects_lightmapped_mesh_diffuse: false,
                shadow_depth_bias: 0.4,
                shadow_normal_bias: 2.5,
                ..default()
            },
            cascade_config,
            sun_transform,
        ))
        .id();
    spawned.push(sun_entity);

    // 2. Budgeted pool of subtle atmospheric PointLights from BSP entities.
    let candidates = extract_static_point_lights(bsp, MAX_STATIC_POINT_LIGHTS);
    for (rank, light) in candidates.into_iter().enumerate() {
        let vis = if rank < profile.max_point_lights {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        };
        let pos_bevy = et_to_bevy_pos(light.origin_et);
        // Scale luminous power to Quake units (1m ≈ 36 Quake units -> distance^2 is ~1300x larger).
        let lumens = (light.radius_et * light.radius_et * 18.0).clamp(150_000.0, 4_500_000.0);

        let base_color = Color::srgb(light.color_rgb[0], light.color_rgb[1], light.color_rgb[2]);
        let phase = (light.origin_et.x * 0.13 + light.origin_et.y * 0.29 + rank as f32 * 1.7)
            .rem_euclid(std::f32::consts::TAU);
        let entity = commands
            .spawn((
                Name::new(format!("MapPointLight_{rank}")),
                MapEntity,
                MapPointLight {
                    budget_rank: rank,
                    is_fire: light.is_fire,
                    base_intensity: lumens,
                    base_color,
                    flicker_phase: phase,
                },
                PointLight {
                    color: base_color,
                    intensity: lumens,
                    range: light.radius_et,
                    radius: 8.0,
                    shadow_maps_enabled: false,
                    affects_lightmapped_mesh_diffuse: false,
                    ..default()
                },
                Transform::from_translation(pos_bevy),
                vis,
            ))
            .id();
        spawned.push(entity);
    }

    spawned
}

#[cfg(test)]
mod tests {
    use super::*;
    use etgold_bsp::LIGHTMAP_BYTES;

    #[test]
    fn f32_to_f16_bits_encodes_key_values_accurately() {
        assert_eq!(f32_to_f16_bits(0.0), 0x0000);
        assert_eq!(f32_to_f16_bits(1.0), 0x3C00);
        assert_eq!(f32_to_f16_bits(2.0), 0x4000);
        assert_eq!(f32_to_f16_bits(0.5), 0x3800);
        assert_eq!(f32_to_f16_bits(-1.0), 0xBC00);
        // Clamps overflow cleanly instead of emitting +Inf.
        assert_eq!(f32_to_f16_bits(100_000.0), 0x7BFF);
    }

    #[test]
    fn lightmap_hdr_conversion_preserves_monotonicity_and_overbright() {
        let black = lightmap_texel_to_linear_hdr([0, 0, 0], DEFAULT_LIGHTMAP_OVERBRIGHT);
        let mid = lightmap_texel_to_linear_hdr([128, 128, 128], DEFAULT_LIGHTMAP_OVERBRIGHT);
        let white = lightmap_texel_to_linear_hdr([255, 255, 255], DEFAULT_LIGHTMAP_OVERBRIGHT);

        assert_eq!(black, [0.0, 0.0, 0.0]);
        // x4 in gamma space: 128 overflows and normalises to full white, like ET.
        assert!((mid[0] - 1.0).abs() < 1e-5);
        assert!((white[0] - 1.0).abs() < 1e-5);
        // A dark texel (16) becomes 64/255 in gamma space before linearisation.
        let dark = lightmap_texel_to_linear_hdr([16, 16, 16], DEFAULT_LIGHTMAP_OVERBRIGHT);
        assert!((dark[0] - (64.0_f32 / 255.0).powf(2.2)).abs() < 1e-5);
        // Overflow normalises by colour instead of saturating each channel.
        let warm = lightmap_texel_to_linear_hdr([128, 64, 32], DEFAULT_LIGHTMAP_OVERBRIGHT);
        assert!((warm[0] - 1.0).abs() < 1e-5);
        assert!((warm[1] - (127.5_f32 / 255.0).powf(2.2)).abs() < 1e-3);
        assert!(warm[2] < warm[1]);
    }

    #[test]
    fn decode_bsp_lightmap_produces_128x128_rgba16float_image() {
        let lm = BspLightmap {
            data: vec![128; LIGHTMAP_BYTES],
        };
        let img = decode_bsp_lightmap(&lm, 2.0);
        assert_eq!(img.texture_descriptor.size.width, LIGHTMAP_WIDTH as u32);
        assert_eq!(img.texture_descriptor.size.height, LIGHTMAP_HEIGHT as u32);
        assert_eq!(img.texture_descriptor.format, TextureFormat::Rgba16Float);
        assert_eq!(
            img.data.as_ref().map(Vec::len),
            Some(LIGHTMAP_WIDTH * LIGHTMAP_HEIGHT * 8)
        );
    }

    #[test]
    fn sun_transform_points_incoming_rays_from_sun_toward_origin() {
        // Sun directly overhead (+Z in ET -> +Y in Bevy) shines straight down (-Y in Bevy).
        let t = sun_transform_from_zup_dir(glam::Vec3::Z);
        let light_ray_dir = t.forward().as_vec3();
        assert!((light_ray_dir - Vec3::NEG_Y).length() < 1e-4);

        // Sun in East (+X in ET -> +X in Bevy) shines West (-X in Bevy).
        let t_east = sun_transform_from_zup_dir(glam::Vec3::X);
        let ray_east = t_east.forward().as_vec3();
        assert!((ray_east - Vec3::NEG_X).length() < 1e-4);
    }

    #[test]
    fn lightgrid_sampling_distinguishes_bright_outdoor_and_dim_indoor_cells() {
        use etgold_bsp::{
            BSP_MAGIC, BSP_VERSION, BspHeader, BspVisData, LUMP_COUNT, LightGrid, LightGridCell,
            LumpDirEntry,
        };

        // 2x1x1 lightgrid: x=0 is dark indoor (ambient 40, directed 20), x=1 is sunlit outdoor.
        let grid = LightGrid {
            origin: glam::Vec3::ZERO,
            cell_size: glam::Vec3::new(64.0, 64.0, 128.0),
            bounds: [2, 1, 1],
            cells: vec![
                LightGridCell {
                    ambient: [40, 35, 30],
                    directed: [20, 20, 20],
                    lat_long: [0, 0],
                },
                LightGridCell {
                    ambient: [200, 190, 175],
                    directed: [240, 230, 200],
                    lat_long: [0, 0],
                },
            ],
        };
        let bsp = BspMap {
            header: BspHeader {
                magic: BSP_MAGIC,
                version: BSP_VERSION,
                lumps: [LumpDirEntry {
                    offset: 0,
                    length: 0,
                }; LUMP_COUNT],
            },
            entities: Vec::new(),
            shaders: Vec::new(),
            planes: Vec::new(),
            nodes: Vec::new(),
            leaves: Vec::new(),
            leaf_faces: Vec::new(),
            leaf_brushes: Vec::new(),
            models: Vec::new(),
            brushes: Vec::new(),
            brush_sides: Vec::new(),
            draw_verts: Vec::new(),
            draw_indexes: Vec::new(),
            fogs: Vec::new(),
            faces: Vec::new(),
            lightmaps: Vec::new(),
            light_grid: grid,
            vis_data: BspVisData::default(),
        };

        let indoor = lightgrid_entity_tint(&bsp, et_to_bevy_pos(glam::Vec3::new(0.0, 0.0, 0.0)));
        let outdoor = lightgrid_entity_tint(&bsp, et_to_bevy_pos(glam::Vec3::new(64.0, 0.0, 0.0)));
        let indoor_s = indoor.to_srgba();
        let outdoor_s = outdoor.to_srgba();
        assert!(indoor_s.red >= LIGHTGRID_MIN_FLOOR - 1e-4);
        assert!(outdoor_s.red > indoor_s.red + 0.4);
        assert_ne!(
            quantize_lightgrid_color(indoor),
            quantize_lightgrid_color(outdoor)
        );

        let tinted = multiply_srgb_colors(Color::srgba(0.5, 1.0, 0.5, 0.8), outdoor);
        assert!((tinted.to_srgba().alpha - 0.8).abs() < 1e-4);

        // Verify ECS system applies BSP lightgrid tint to LightgridLit entities.
        let mut app = App::new();
        app.init_resource::<LoadedMapAssets>()
            .init_resource::<Assets<StandardMaterial>>()
            .init_resource::<Assets<Q3EnhancedMaterial>>()
            .add_systems(Update, update_dynamic_lightgrid_system);

        app.world_mut().resource_mut::<LoadedMapAssets>().bsp = Some(std::sync::Arc::new(bsp));
        let mat_handle = app
            .world_mut()
            .resource_mut::<Assets<StandardMaterial>>()
            .add(StandardMaterial::default());
        app.world_mut().spawn((
            GlobalTransform::from_translation(et_to_bevy_pos(glam::Vec3::new(0.0, 0.0, 0.0))),
            LightgridLit::default(),
            MeshMaterial3d(mat_handle.clone()),
        ));
        app.update();

        let mat = app
            .world()
            .resource::<Assets<StandardMaterial>>()
            .get(&mat_handle)
            .expect("material");
        assert!((mat.base_color.to_srgba().red - indoor_s.red).abs() < 1e-3);
    }
}
