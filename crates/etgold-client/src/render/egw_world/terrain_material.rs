//! GPU splat material for `.egw` terrain tiles (#52).
//!
//! [`EgwTerrainMaterial`] extends [`StandardMaterial`] with a small WESL fragment
//! (`assets/shaders/egw_terrain.wgsl`) that blends up to four world-space tiled layer textures by
//! each tile's RGBA splat map at full texture resolution, instead of baking one ≤512² albedo per
//! 12k-unit tile on the CPU. The CPU bake in `egw_world.rs` stays the fallback: on the `Software`
//! tier, when [`EgwTerrainMaterialPlugin`] is not installed (headless tests), when a tile has no
//! splat map or no layer texture, or when `ETGOLD_EGW_TERRAIN_SHADER=0` is set.

use bevy::asset::uuid_handle;
use bevy::pbr::{ExtendedMaterial, MaterialExtension};
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType};
use bevy::shader::ShaderRef;

use crate::hardware_profile::HardwareTier;
use crate::render::shader_reload::{ShaderKind, register_embedded_shader};

/// Stable handle of the embedded `egw_terrain.wgsl` shader.
pub const EGW_TERRAIN_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-00000000e601");

/// Embedded terrain splat shader source (WESL).
pub const EGW_TERRAIN_SHADER_SOURCE: &str =
    include_str!("../../../assets/shaders/egw_terrain.wgsl");

/// Environment kill switch: `ETGOLD_EGW_TERRAIN_SHADER=0` forces the CPU-baked terrain path.
pub const EGW_TERRAIN_SHADER_ENV: &str = "ETGOLD_EGW_TERRAIN_SHADER";

/// Weight of the rotated coarse anti-tiling sample mixed into every layer.
pub const EGW_TERRAIN_COARSE_MIX: f32 = 0.3;

/// Distance (Quake units) where fine terrain detail starts fading into the coarse anti-tiling tap.
pub const EGW_TERRAIN_DETAIL_FADE_START: f32 = 5_000.0;

/// Distance (Quake units) beyond which terrain skips the fine tap completely (#139).
pub const EGW_TERRAIN_DETAIL_FADE_END: f32 = 14_000.0;

/// Distance (Quake units) where baked horizon ridge self-shadowing begins fading in past CSM.
pub const EGW_TERRAIN_HORIZON_SHADOW_START: f32 = 3_500.0;

/// Strength (`0..1`) of baked far terrain horizon self-shadowing (#139).
pub const EGW_TERRAIN_HORIZON_SHADOW_STRENGTH: f32 = 0.75;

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
    /// scale, `w` reserved.
    pub info: Vec4,
    /// `x` = tile origin X (ET), `y` = tile origin Y (ET), `z` = tile size (`> 0` enables GPU
    /// CDLOD vertex displacement + geomorphing), `w` = unit patch grid quads.
    pub tile_bounds: Vec4,
    /// `x` = detail fade start, `y` = detail fade end, `z` = horizon shadow start,
    /// `w` = horizon shadow strength.
    pub detail_params: Vec4,
}

/// Splat blending and GPU displacement inputs bound at material slots `100..=108`.
///
/// Every texture is always bound (missing layers use a 1×1 white repeat texture tinted through
/// [`EgwTerrainUniform::layer_tint`]) so the shared layer sampler (taken from `layer0`) repeats.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct EgwTerrainExtension {
    /// Layer scales, tints, layer count, tile displacement bounds, and distance detail params.
    #[uniform(100)]
    pub params: EgwTerrainUniform,
    /// RGBA splat weights in tile UV (linear `Rgba8Unorm`, clamped).
    #[texture(101)]
    #[sampler(102)]
    pub splat: Option<Handle<Image>>,
    /// Layer 0 albedo (sRGB, repeating; its sampler is shared by every layer).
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

/// Registers the terrain splat shader and [`EgwTerrainMaterial`]'s render pipeline.
#[derive(Debug, Default)]
pub struct EgwTerrainMaterialPlugin;

impl Plugin for EgwTerrainMaterialPlugin {
    fn build(&self, app: &mut App) {
        register_egw_terrain_shader(app);
        app.add_plugins(MaterialPlugin::<EgwTerrainMaterial>::default());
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
        for binding in 100..=108 {
            assert!(
                EGW_TERRAIN_SHADER_SOURCE.contains(&format!("@binding({binding})")),
                "binding {binding}"
            );
        }
        assert!(EGW_TERRAIN_SHADER_SOURCE.contains("fn vertex("));
        assert!(EGW_TERRAIN_SHADER_SOURCE.contains("fn fragment("));
    }
}
