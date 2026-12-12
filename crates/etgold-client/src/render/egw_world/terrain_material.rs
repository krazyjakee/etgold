//! GPU splat material for `.egw` terrain tiles.
//!
//! [`EgwTerrainMaterial`] extends [`StandardMaterial`] with a small WESL fragment
//! (`assets/shaders/egw_terrain.wgsl`) that blends up to four world-space tiled layer textures by
//! each tile's RGBA splat map at full texture resolution, instead of baking one ≤512² albedo per
//! 12k-unit tile on the CPU. The CPU bake in `egw_world.rs` stays the fallback: on the `Software`
//! tier, when [`EgwTerrainMaterialPlugin`] is not installed (headless tests), when a tile has no
//! splat map or no layer texture, or when `ETGOLD_EGW_TERRAIN_SHADER=0` is set.

use std::collections::HashMap;

use bevy::asset::{AssetId, RenderAssetUsages, uuid_handle};
use bevy::image::{ImageAddressMode, ImageSampler, ImageSamplerDescriptor};
use bevy::pbr::{ExtendedMaterial, MaterialExtension};
use bevy::prelude::*;
use bevy::render::render_resource::{
    AsBindGroup, Extent3d, ShaderType, TextureDimension, TextureFormat,
};
use bevy::shader::ShaderRef;

use crate::hardware_profile::HardwareTier;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::render::shader_reload::{ShaderKind, register_embedded_shader};

/// Stable handle of the embedded `egw_terrain.wgsl` shader.
pub const EGW_TERRAIN_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-00000000e601");

/// Embedded terrain splat shader source (WESL).
pub const EGW_TERRAIN_SHADER_SOURCE: &str =
    include_str!("../../../assets/shaders/egw_terrain.wgsl");

/// Environment kill switch: `ETGOLD_EGW_TERRAIN_SHADER=0` forces the CPU-baked terrain path.
pub const EGW_TERRAIN_SHADER_ENV: &str = "ETGOLD_EGW_TERRAIN_SHADER";

/// Weight of the rotated coarse anti-tiling sample mixed into every layer, reached at
/// [`EGW_TERRAIN_COARSE_RAMP_END`].
pub const EGW_TERRAIN_COARSE_MIX: f32 = 0.3;

/// Camera distance (Quake units) where the coarse anti-tiling mix starts ramping in from `0`, so
/// the ground at eye level shows only the fine tap. Mirrors `EGW_COARSE_RAMP_START` in
/// `egw_terrain.wgsl`.
pub const EGW_TERRAIN_COARSE_RAMP_START: f32 = 192.0;

/// Camera distance (Quake units) where the coarse anti-tiling mix reaches
/// [`EGW_TERRAIN_COARSE_MIX`]. Mirrors `EGW_COARSE_RAMP_END` in `egw_terrain.wgsl`.
pub const EGW_TERRAIN_COARSE_RAMP_END: f32 = 2048.0;

/// Distance (Quake units) where fine terrain detail starts fading into the coarse anti-tiling tap.
pub const EGW_TERRAIN_DETAIL_FADE_START: f32 = 5_000.0;

/// Distance (Quake units) beyond which terrain skips the fine tap completely.
pub const EGW_TERRAIN_DETAIL_FADE_END: f32 = 14_000.0;

/// Distance (Quake units) where per-layer terrain normal & ORM micro-detail begins fading out.
/// Mirrors `EGW_PBR_FADE_START` in `egw_terrain.wgsl`.
pub const EGW_TERRAIN_PBR_FADE_START: f32 = 1_400.0;

/// Distance (Quake units) beyond which terrain skips per-layer normal & ORM texture fetches
/// completely. Mirrors `EGW_PBR_FADE_END` in `egw_terrain.wgsl`.
pub const EGW_TERRAIN_PBR_FADE_END: f32 = 3_600.0;

/// Distance (Quake units) where baked horizon ridge self-shadowing begins fading in past CSM.
pub const EGW_TERRAIN_HORIZON_SHADOW_START: f32 = 3_500.0;

/// Strength (`0..1`) of baked far terrain horizon self-shadowing.
pub const EGW_TERRAIN_HORIZON_SHADOW_STRENGTH: f32 = 0.75;

/// Value of the Classic lighting bit (bit 8) in [`EgwTerrainUniform::info`] `.w`, above the eight
/// per-layer PBR map bits: `egw_terrain.wgsl` then lights the terrain with its lean
/// sun-diffuse + ambient path instead of Bevy's full PBR lighting. Set live by
/// `sync_egw_terrain_preset_system` in [`VisualPreset::Classic`], where the PBR map bits are
/// always clear. Mirrors `EGW_CLASSIC_LIGHTING_BIT` in the shader.
pub const EGW_TERRAIN_CLASSIC_LIGHTING_FLAG: f32 = 256.0;

/// Environment variable keeping Bevy's full PBR terrain lighting in the Classic preset
/// (`"0"` / `"false"` / `"off"`), for A/B comparisons against the lean Classic lighting path.
pub const EGW_CLASSIC_LIGHTING_ENV: &str = "ETGOLD_EGW_CLASSIC_LIGHTING";

/// Whether [`EGW_CLASSIC_LIGHTING_ENV`] leaves the lean Classic terrain lighting enabled (read
/// once).
fn classic_lighting_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        !std::env::var(EGW_CLASSIC_LIGHTING_ENV).is_ok_and(|value| {
            let value = value.trim();
            value == "0" || value.eq_ignore_ascii_case("false") || value.eq_ignore_ascii_case("off")
        })
    })
}

/// Default terrain perceptual roughness when a layer has no `_r` or `_orm` sidecar.
pub const EGW_TERRAIN_DEFAULT_ROUGHNESS: f32 = 0.93;

/// Default dielectric reflectance for matte `.egw` terrain surfaces (turf, soil, gravel, rock).
///
/// Stock W:ET terrain albedos sit near `0.01..0.03` linear; higher dielectric reflectance (e.g.
/// `0.18`, `F90 ~= 0.26`) produces grazing forward-sun GGX specular brighter than the diffuse
/// texture itself, washing sunlit hillsides into flat grey.
pub const EGW_TERRAIN_DEFAULT_REFLECTANCE: f32 = 0.06;

/// Bitmask flags in [`EgwTerrainUniform::info`] (`.w`) enabling per-layer normal maps (`0..=3`).
pub const EGW_TERRAIN_PBR_NORMAL_BITS: [u32; 4] = [1 << 0, 1 << 1, 1 << 2, 1 << 3];

/// Bitmask flags in [`EgwTerrainUniform::info`] (`.w`) enabling per-layer ORM maps (`0..=3`).
pub const EGW_TERRAIN_PBR_ORM_BITS: [u32; 4] = [1 << 4, 1 << 5, 1 << 6, 1 << 7];

/// Terrain tile material: Bevy PBR plus GPU splat-map layer blending and CDLOD displacement.
pub type EgwTerrainMaterial = ExtendedMaterial<StandardMaterial, EgwTerrainExtension>;

/// Uniform block of [`EgwTerrainExtension`] (mirrors `EgwTerrainUniform` in the shader).
#[derive(Clone, Copy, Debug, Default, PartialEq, ShaderType, Reflect)]
pub struct EgwTerrainUniform {
    /// World units (id Tech 3 XY) per texture repeat of layers `0..=3` (`x..w`).
    pub layer_scale: Vec4,
    /// Linear RGB multiplier per layer (`1` for textured layers, a biome tint for missing ones).
    pub layer_tint: [Vec4; 4],
    /// `x` = active layer count (`1..=4`), `y` = coarse anti-tiling mix, `z` = quadtree split
    /// scale, `w` = packed per-layer PBR map bitmask (`pack_terrain_pbr_flags`; `0` disables
    /// per-layer normal/ORM sampling on Low tier or albedo-only tiles).
    pub info: Vec4,
    /// `x` = tile origin X (ET), `y` = tile origin Y (ET), `z` = tile size (`> 0` enables GPU
    /// CDLOD vertex displacement + geomorphing), `w` = unit patch grid quads.
    pub tile_bounds: Vec4,
    /// `x` = detail fade start, `y` = detail fade end, `z` = horizon shadow start,
    /// `w` = horizon shadow strength.
    pub detail_params: Vec4,
}

/// Splat blending, per-layer PBR maps, and GPU displacement inputs bound at material slots
/// `100..=116`.
///
/// Every albedo texture is always bound (missing layers use a 1×1 white repeat texture tinted
/// through [`EgwTerrainUniform::layer_tint`]) so the shared layer sampler (taken from `layer0`)
/// repeats across all albedo, normal, and ORM maps without adding extra sampler bindings.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct EgwTerrainExtension {
    /// Layer scales, tints, layer count, tile displacement bounds, and distance detail params.
    #[uniform(100)]
    pub params: EgwTerrainUniform,
    /// RGBA splat weights in tile UV (linear `Rgba8Unorm`, clamped).
    #[texture(101)]
    #[sampler(102)]
    pub splat: Option<Handle<Image>>,
    /// Layer 0 albedo (sRGB, repeating; its sampler is shared by every layer, normal, and ORM).
    #[texture(103)]
    #[sampler(104)]
    pub layer0: Option<Handle<Image>>,
    /// Layer 1 albedo.
    #[texture(105)]
    pub layer1: Option<Handle<Image>>,
    /// Layer 2 albedo.
    #[texture(106)]
    pub layer2: Option<Handle<Image>>,
    /// Layer 3 albedo.
    #[texture(107)]
    pub layer3: Option<Handle<Image>>,
    /// Per-tile `Rgba32Float` height/normal/horizon map (`textureLoad` only, unfilterable).
    #[texture(108, filterable = false)]
    pub height_data: Option<Handle<Image>>,
    /// Layer 0 tangent-space normal map (`Rgba8Unorm`, repeating; fallback 1×1 flat normal).
    #[texture(109)]
    pub normal0: Option<Handle<Image>>,
    /// Layer 1 tangent-space normal map.
    #[texture(110)]
    pub normal1: Option<Handle<Image>>,
    /// Layer 2 tangent-space normal map.
    #[texture(111)]
    pub normal2: Option<Handle<Image>>,
    /// Layer 3 tangent-space normal map.
    #[texture(112)]
    pub normal3: Option<Handle<Image>>,
    /// Layer 0 packed ORM map (linear `Rgba8Unorm`, repeating: `R` = AO, `G` = roughness).
    #[texture(113)]
    pub orm0: Option<Handle<Image>>,
    /// Layer 1 packed ORM map.
    #[texture(114)]
    pub orm1: Option<Handle<Image>>,
    /// Layer 2 packed ORM map.
    #[texture(115)]
    pub orm2: Option<Handle<Image>>,
    /// Layer 3 packed ORM map.
    #[texture(116)]
    pub orm3: Option<Handle<Image>>,
}

impl MaterialExtension for EgwTerrainExtension {
    fn vertex_shader() -> ShaderRef {
        EGW_TERRAIN_SHADER_HANDLE.into()
    }

    fn fragment_shader() -> ShaderRef {
        EGW_TERRAIN_SHADER_HANDLE.into()
    }

    fn prepass_vertex_shader() -> ShaderRef {
        EGW_TERRAIN_SHADER_HANDLE.into()
    }

    fn prepass_fragment_shader() -> ShaderRef {
        EGW_TERRAIN_SHADER_HANDLE.into()
    }

    fn deferred_vertex_shader() -> ShaderRef {
        EGW_TERRAIN_SHADER_HANDLE.into()
    }

    fn deferred_fragment_shader() -> ShaderRef {
        EGW_TERRAIN_SHADER_HANDLE.into()
    }
}

/// Register the embedded `egw_terrain.wgsl` WESL shader.
pub fn register_egw_terrain_shader(app: &mut App) {
    register_embedded_shader(
        app,
        &EGW_TERRAIN_SHADER_HANDLE,
        "egw_terrain.wgsl",
        "embedded://etgold_client/egw_terrain.wesl",
        ShaderKind::Wesl,
        EGW_TERRAIN_SHADER_SOURCE,
    );
}

/// Tracks each [`EgwTerrainMaterial`]'s authored per-layer PBR map bitmask (`info.w`) so
/// switching to [`VisualPreset::Classic`] skips per-layer normal/ORM sampling live without
/// recompiling terrain pipelines, and switching back to [`VisualPreset::EtGold`] restores it.
/// The coarse anti-tiling mix (`info.y`) follows the preset the same way, so a world loaded under
/// `ET Gold` drops to Classic's single texture tap per layer (not two) on a live switch.
#[derive(Default)]
struct EgwTerrainPresetSyncState {
    /// `(classic, classic_lighting)` the materials were last synchronized for.
    last_classic: Option<(bool, bool)>,
    saved_pbr_flags: HashMap<AssetId<EgwTerrainMaterial>, f32>,
    scratch_ids: Vec<AssetId<EgwTerrainMaterial>>,
}

fn sync_egw_terrain_preset_system(
    settings: Option<Res<RenderSettings>>,
    mut materials: Option<ResMut<Assets<EgwTerrainMaterial>>>,
    mut events: MessageReader<AssetEvent<EgwTerrainMaterial>>,
    mut state: Local<EgwTerrainPresetSyncState>,
) {
    let (Some(settings), Some(materials)) = (settings.as_deref(), materials.as_deref_mut()) else {
        return;
    };
    let classic = settings.preset == VisualPreset::Classic;
    // The lean lighting path has no shadow term: keep Bevy's PBR lighting whenever a Classic
    // setup opts back into sun shadows (`r_shadowQuality` override).
    let classic_lighting =
        classic && classic_lighting_enabled() && !settings.profile().directional_shadows;
    let preset_changed = state.last_classic != Some((classic, classic_lighting));

    state.scratch_ids.clear();
    let mut any_removed = false;
    for ev in events.read() {
        match ev {
            AssetEvent::Added { id } => state.scratch_ids.push(*id),
            AssetEvent::Removed { id } => {
                state.saved_pbr_flags.remove(id);
                any_removed = true;
            }
            _ => {}
        }
    }
    if !preset_changed && state.scratch_ids.is_empty() && !any_removed {
        return;
    }
    state.last_classic = Some((classic, classic_lighting));

    if preset_changed {
        state.scratch_ids.clear();
        state.scratch_ids.extend(materials.iter().map(|(id, _)| id));
        state
            .saved_pbr_flags
            .retain(|id, _| materials.contains(*id));
    }

    let state = &mut *state;
    for id in state.scratch_ids.drain(..) {
        let Some(current) = materials.get(id).map(|m| m.extension.params.info) else {
            continue;
        };
        // The Classic lighting bit is ours: never remember it as part of the authored mask.
        let authored_w = if current.w >= EGW_TERRAIN_CLASSIC_LIGHTING_FLAG {
            current.w - EGW_TERRAIN_CLASSIC_LIGHTING_FLAG
        } else {
            current.w
        };
        let saved = *state.saved_pbr_flags.entry(id).or_insert(authored_w);
        let desired_w = match (classic, classic_lighting) {
            (true, true) => EGW_TERRAIN_CLASSIC_LIGHTING_FLAG,
            (true, false) => 0.0,
            (false, _) => saved,
        };
        let desired_y = if classic { 0.0 } else { EGW_TERRAIN_COARSE_MIX };
        if ((current.w - desired_w).abs() > 1e-4 || (current.y - desired_y).abs() > 1e-4)
            && let Some(mut mat) = materials.get_mut(id)
        {
            mat.extension.params.info.w = desired_w;
            mat.extension.params.info.y = desired_y;
        }
    }
}

/// Registers the terrain splat shader and [`EgwTerrainMaterial`]'s render pipeline.
#[derive(Debug, Default)]
pub struct EgwTerrainMaterialPlugin;

impl Plugin for EgwTerrainMaterialPlugin {
    fn build(&self, app: &mut App) {
        register_egw_terrain_shader(app);
        app.add_plugins(MaterialPlugin::<EgwTerrainMaterial>::default())
            .add_systems(Update, sync_egw_terrain_preset_system);
    }
}

/// Whether `.egw` terrain should use the GPU splat material on `tier`, given the value of
/// [`EGW_TERRAIN_SHADER_ENV`] (`"0"` / `"false"` / `"off"` disable it).
#[must_use]
pub fn gpu_terrain_enabled(tier: Option<HardwareTier>, env_value: Option<&str>) -> bool {
    let disabled = env_value.is_some_and(|v| {
        let v = v.trim();
        v == "0" || v.eq_ignore_ascii_case("false") || v.eq_ignore_ascii_case("off")
    });
    !disabled && tier != Some(HardwareTier::Software)
}

/// Whether per-splat-layer terrain normal (`_n`) and roughness/ORM (`_r`/`_orm`) maps should be
/// sampled on `tier`.
///
/// Active on `Mid` and `High` tiers (and when tier detection has not run); disabled on `Low` and
/// `Software` tiers to keep fragment bandwidth minimal on 2012-class GPUs.
#[must_use]
pub fn terrain_pbr_maps_enabled(tier: Option<HardwareTier>) -> bool {
    !matches!(tier, Some(HardwareTier::Low | HardwareTier::Software))
}

/// Pack per-layer normal (`_n`) and ORM/roughness (`_r`/`_orm`) availability into the bitmask
/// stored in [`EgwTerrainUniform::info`] (`.w`) (`0.0` when disabled or when no layer has maps).
#[must_use]
pub fn pack_terrain_pbr_flags(has_normal: [bool; 4], has_orm: [bool; 4], enabled: bool) -> f32 {
    if !enabled {
        return 0.0;
    }
    let mut bits = 0_u32;
    for (&has_n, &bit) in has_normal.iter().zip(&EGW_TERRAIN_PBR_NORMAL_BITS) {
        if has_n {
            bits |= bit;
        }
    }
    for (&has_o, &bit) in has_orm.iter().zip(&EGW_TERRAIN_PBR_ORM_BITS) {
        if has_o {
            bits |= bit;
        }
    }
    bits as f32
}

/// Build a 1×1 repeating linear flat tangent-space normal map (`[128, 128, 255, 255]`) used as the
/// neutral fallback binding for terrain layers without a `_n` normal map.
#[must_use]
pub fn build_flat_normal_image() -> Image {
    build_1x1_linear_repeat_image([128, 128, 255, 255])
}

/// Build a 1×1 repeating linear ORM map (`R = 255` AO, `G = roughness`, `B = 0`, `A = 255`) used
/// as the neutral fallback binding for terrain layers without `_r` / `_orm` sidecars.
#[must_use]
pub fn build_default_orm_image(perceptual_roughness: f32) -> Image {
    let rough = if perceptual_roughness.is_finite() {
        perceptual_roughness.clamp(0.089, 1.0)
    } else {
        EGW_TERRAIN_DEFAULT_ROUGHNESS
    };
    let rough_u8 = (rough * 255.0).round() as u8;
    build_1x1_linear_repeat_image([255, rough_u8, 0, 255])
}

fn build_1x1_linear_repeat_image(pixel: [u8; 4]) -> Image {
    let mut img = Image::new(
        Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        pixel.to_vec(),
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::RENDER_WORLD,
    );
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::Repeat,
        address_mode_v: ImageAddressMode::Repeat,
        ..ImageSamplerDescriptor::linear()
    });
    img
}

/// Pack optional `_orm` (`R = AO`, `G = roughness`, `B = metallic`) and/or standalone `_r`
/// (grayscale roughness) sidecar images into a single linear `Rgba8` ORM image for a terrain
/// splat layer.
///
/// Channel precedence matches `render::material::textures::compose_metallic_roughness_sidecars`:
/// - `R` (AO): `orm.r`, else `255` (`1.0`)
/// - `G` (roughness): `roughness.g`, else `orm.g`, else `fallback_roughness`
/// - `B` (metallic): `orm.b`, else `0`
/// - `A`: `255`
#[must_use]
pub fn compose_terrain_orm_rgba(
    orm: Option<&image::RgbaImage>,
    roughness: Option<&image::RgbaImage>,
    fallback_roughness: f32,
) -> Option<image::RgbaImage> {
    let primary = roughness.or(orm)?;
    let (w, h) = primary.dimensions();
    if w == 0 || h == 0 {
        return None;
    }
    let fallback_r = if fallback_roughness.is_finite() {
        (fallback_roughness.clamp(0.089, 1.0) * 255.0).round() as u8
    } else {
        (EGW_TERRAIN_DEFAULT_ROUGHNESS * 255.0).round() as u8
    };
    let sample_at = |img: &image::RgbaImage, x: u32, y: u32| -> [u8; 4] {
        let (sw, sh) = img.dimensions();
        if sw == 0 || sh == 0 {
            return [255, fallback_r, 0, 255];
        }
        let sx = ((u64::from(x) * u64::from(sw)) / u64::from(w)).min(u64::from(sw - 1)) as u32;
        let sy = ((u64::from(y) * u64::from(sh)) / u64::from(h)).min(u64::from(sh - 1)) as u32;
        img.get_pixel(sx, sy).0
    };

    let mut out = image::RgbaImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let orm_px = orm.map(|img| sample_at(img, x, y));
            let r_px = roughness.map(|img| sample_at(img, x, y));
            let ao = orm_px.map_or(255, |px| px[0]);
            let rough = r_px
                .map(|px| px[1])
                .or_else(|| orm_px.map(|px| px[1]))
                .unwrap_or(fallback_r);
            let metal = orm_px.map_or(0, |px| px[2]);
            out.put_pixel(x, y, image::Rgba([ao, rough, metal, 255]));
        }
    }
    Some(out)
}

/// Derive VFS candidate paths for a terrain PBR sidecar (`"_n"`, `"_orm"`, or `"_r"`) from a
/// layer's base texture path (with or without extension).
///
/// Rejects empty, absolute, or parent-traversal (`..`) paths cleanly.
#[must_use]
pub fn derive_sidecar_candidates(base_path: &str, suffix: &str) -> Vec<String> {
    let trimmed = base_path.trim().replace('\\', "/");
    if trimmed.is_empty()
        || suffix.is_empty()
        || trimmed.starts_with('/')
        || trimmed.split('/').any(|seg| seg == "..")
    {
        return Vec::new();
    }
    let last_slash = trimmed.rfind('/').map_or(0, |i| i + 1);
    let (stem, orig_ext) = match trimmed[last_slash..].rfind('.') {
        Some(dot) if dot > 0 => {
            let split = last_slash + dot;
            (&trimmed[..split], Some(&trimmed[split + 1..]))
        }
        _ => (trimmed.as_str(), None),
    };
    let mut out = Vec::with_capacity(4);
    if let Some(ext) = orig_ext
        && !ext.is_empty()
    {
        out.push(format!("{stem}{suffix}.{ext}"));
    }
    for ext in ["png", "tga", "webp", "jpg"] {
        if orig_ext.is_some_and(|e| e.eq_ignore_ascii_case(ext)) {
            continue;
        }
        out.push(format!("{stem}{suffix}.{ext}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_terrain_is_skipped_on_software_and_by_env_switch() {
        assert!(gpu_terrain_enabled(Some(HardwareTier::High), None));
        assert!(gpu_terrain_enabled(None, Some("1")));
        assert!(!gpu_terrain_enabled(Some(HardwareTier::Software), None));
        assert!(!gpu_terrain_enabled(Some(HardwareTier::Low), Some("0")));
        assert!(!gpu_terrain_enabled(None, Some(" off ")));
    }

    #[test]
    fn shader_declares_every_extension_binding() {
        for binding in 100..=116 {
            assert!(
                EGW_TERRAIN_SHADER_SOURCE.contains(&format!("@binding({binding})")),
                "binding {binding}"
            );
        }
        assert!(EGW_TERRAIN_SHADER_SOURCE.contains("fn vertex("));
        assert!(EGW_TERRAIN_SHADER_SOURCE.contains("fn fragment("));
        assert!(EGW_TERRAIN_SHADER_SOURCE.contains("fn egw_hex_lattice("));
        assert!(EGW_TERRAIN_SHADER_SOURCE.contains("fn egw_macro_variation("));
        assert!(EGW_TERRAIN_SHADER_SOURCE.contains("fn egw_sample_layer_grad("));
    }

    #[test]
    fn shader_coarse_ramp_matches_rust_mirror() {
        let start =
            format!("const EGW_COARSE_RAMP_START: f32 = {EGW_TERRAIN_COARSE_RAMP_START:.1};");
        let end = format!("const EGW_COARSE_RAMP_END: f32 = {EGW_TERRAIN_COARSE_RAMP_END:.1};");
        assert!(EGW_TERRAIN_SHADER_SOURCE.contains(&start), "{start}");
        assert!(EGW_TERRAIN_SHADER_SOURCE.contains(&end), "{end}");
        let pbr_start = format!("const EGW_PBR_FADE_START: f32 = {EGW_TERRAIN_PBR_FADE_START:.1};");
        let pbr_end = format!("const EGW_PBR_FADE_END: f32 = {EGW_TERRAIN_PBR_FADE_END:.1};");
        assert!(
            EGW_TERRAIN_SHADER_SOURCE.contains(&pbr_start),
            "{pbr_start}"
        );
        assert!(EGW_TERRAIN_SHADER_SOURCE.contains(&pbr_end), "{pbr_end}");
        const {
            assert!(EGW_TERRAIN_COARSE_RAMP_START < EGW_TERRAIN_COARSE_RAMP_END);
            assert!(EGW_TERRAIN_PBR_FADE_START < EGW_TERRAIN_PBR_FADE_END);
        }
    }

    #[test]
    fn terrain_pbr_maps_gate_by_hardware_tier_and_pack_bitmask() {
        assert!(terrain_pbr_maps_enabled(Some(HardwareTier::High)));
        assert!(terrain_pbr_maps_enabled(Some(HardwareTier::Mid)));
        assert!(terrain_pbr_maps_enabled(None));
        assert!(!terrain_pbr_maps_enabled(Some(HardwareTier::Low)));
        assert!(!terrain_pbr_maps_enabled(Some(HardwareTier::Software)));

        let disabled = pack_terrain_pbr_flags([true; 4], [true; 4], false);
        assert_eq!(disabled, 0.0);

        let mixed =
            pack_terrain_pbr_flags([true, false, true, false], [false, true, false, true], true);
        // Normal bits 0 and 2 (1 + 4 = 5) plus ORM bits 1 and 3 (32 + 128 = 160) => 165.
        assert_eq!(mixed as u32, 0b1010_0101);
    }

    #[test]
    fn compose_terrain_orm_rgba_merges_orm_and_standalone_roughness_sidecars() {
        let empty = compose_terrain_orm_rgba(None, None, EGW_TERRAIN_DEFAULT_ROUGHNESS);
        assert!(empty.is_none());

        // Standalone `_r` sets AO = 255, G = roughness, B = 0.
        let r_only = image::RgbaImage::from_pixel(2, 2, image::Rgba([140, 140, 140, 255]));
        let composed_r = compose_terrain_orm_rgba(None, Some(&r_only), 0.9)
            .expect("standalone roughness must compose");
        assert_eq!(composed_r.get_pixel(0, 0).0, [255, 140, 0, 255]);

        // Packed `_orm` preserves R=AO, G=roughness, B=metallic, and explicit `_r` overrides G.
        let orm = image::RgbaImage::from_pixel(1, 1, image::Rgba([200, 180, 12, 255]));
        let composed_both = compose_terrain_orm_rgba(Some(&orm), Some(&r_only), 0.9)
            .expect("orm + roughness must compose");
        assert_eq!(composed_both.dimensions(), (2, 2));
        assert_eq!(composed_both.get_pixel(1, 1).0, [200, 140, 12, 255]);
    }

    #[test]
    fn derive_sidecar_candidates_normalizes_paths_and_suffixes() {
        let with_ext = derive_sidecar_candidates("textures/terrain/grass.tga", "_n");
        assert_eq!(
            with_ext,
            vec![
                "textures/terrain/grass_n.tga",
                "textures/terrain/grass_n.png",
                "textures/terrain/grass_n.webp",
                "textures/terrain/grass_n.jpg",
            ]
        );

        let no_ext = derive_sidecar_candidates("textures/temperate_sd/grass_dense1", "_orm");
        assert_eq!(
            no_ext,
            vec![
                "textures/temperate_sd/grass_dense1_orm.png",
                "textures/temperate_sd/grass_dense1_orm.tga",
                "textures/temperate_sd/grass_dense1_orm.webp",
                "textures/temperate_sd/grass_dense1_orm.jpg",
            ]
        );

        let escape = derive_sidecar_candidates("../escape/grass.tga", "_n");
        assert!(escape.is_empty());
        let abs = derive_sidecar_candidates("/abs/grass.tga", "_r");
        assert!(abs.is_empty());
    }

    #[test]
    fn fallback_pbr_images_encode_flat_normal_and_default_roughness() {
        let flat_n = build_flat_normal_image();
        assert_eq!(flat_n.data.as_deref(), Some(&[128, 128, 255, 255][..]));
        assert_eq!(flat_n.texture_descriptor.format, TextureFormat::Rgba8Unorm);

        let orm = build_default_orm_image(0.5);
        assert_eq!(orm.data.as_deref(), Some(&[255, 128, 0, 255][..]));
        assert_eq!(orm.texture_descriptor.format, TextureFormat::Rgba8Unorm);

        let nan_orm = build_default_orm_image(f32::NAN);
        let expected_rough = (EGW_TERRAIN_DEFAULT_ROUGHNESS * 255.0).round() as u8;
        assert_eq!(
            nan_orm.data.as_deref(),
            Some(&[255, expected_rough, 0, 255][..])
        );
    }
}
