use bevy::asset::{RenderAssetUsages, uuid_handle};
use bevy::image::{ImageAddressMode, ImageSampler, ImageSamplerDescriptor};
use bevy::pbr::{ExtendedMaterial, MaterialExtension};
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType, TextureFormat};
use bevy::shader::ShaderRef;

use super::super::{materials::load_egw_rgba_image, stock};
use super::EgwGrassState;
use crate::render::image_quality::build_texture_image_from_raw;
use crate::render::shader_reload::{ShaderKind, register_embedded_shader};

/// Stable handle of the embedded `egw_grass.wgsl` shader.
pub const EGW_GRASS_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-00000000e603");

/// Embedded ground grass shader source (WESL).
pub const EGW_GRASS_SHADER_SOURCE: &str = include_str!("../../../../assets/shaders/egw_grass.wgsl");

/// Grass PBR material extended with GPU wind sway and smooth distance sinking.
pub type EgwGrassMaterial = ExtendedMaterial<StandardMaterial, EgwGrassExtension>;

/// Uniform block of [`EgwGrassExtension`] (mirrors `EgwGrassUniform` in `egw_grass.wgsl`).
#[derive(Clone, Copy, Debug, Default, PartialEq, ShaderType, Reflect)]
pub struct EgwGrassUniform {
    /// `xy` = horizontal sway vector (Quake units), `z` = layer wind strength, `w` = 0.
    pub wind_params: Vec4,
    /// `x` = fade start distance, `y` = fade end distance, `z` = alpha cutoff, `w` = 0.
    pub fade_params: Vec4,
}

/// Bindings for [`EgwGrassMaterial`] at material slots `100..=102`.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct EgwGrassExtension {
    #[uniform(100)]
    pub params: EgwGrassUniform,
    #[texture(101)]
    #[sampler(102)]
    pub texture: Option<Handle<Image>>,
}

impl MaterialExtension for EgwGrassExtension {
    fn vertex_shader() -> ShaderRef {
        EGW_GRASS_SHADER_HANDLE.into()
    }

    fn fragment_shader() -> ShaderRef {
        EGW_GRASS_SHADER_HANDLE.into()
    }

    fn prepass_vertex_shader() -> ShaderRef {
        EGW_GRASS_SHADER_HANDLE.into()
    }

    fn prepass_fragment_shader() -> ShaderRef {
        EGW_GRASS_SHADER_HANDLE.into()
    }

    fn deferred_vertex_shader() -> ShaderRef {
        EGW_GRASS_SHADER_HANDLE.into()
    }

    fn deferred_fragment_shader() -> ShaderRef {
        EGW_GRASS_SHADER_HANDLE.into()
    }

    fn enable_shadows() -> bool {
        false
    }
}

/// Register the embedded `egw_grass.wgsl` shader.
pub fn register_egw_grass_shader(app: &mut App) {
    register_embedded_shader(
        app,
        &EGW_GRASS_SHADER_HANDLE,
        "egw_grass.wgsl",
        "embedded://etgold_client/egw_grass.wesl",
        ShaderKind::Wesl,
        EGW_GRASS_SHADER_SOURCE,
    );
}

/// Registers the `.egw` chunked grass shader, material, and state resource.
#[derive(Debug, Default)]
pub struct EgwGrassMaterialPlugin;

impl Plugin for EgwGrassMaterialPlugin {
    fn build(&self, app: &mut App) {
        register_egw_grass_shader(app);
        app.add_plugins(MaterialPlugin::<EgwGrassMaterial>::default())
            .init_resource::<EgwGrassState>();
    }
}

/// Load a grass layer's card texture (file path or Q3 shader name); `None` when it resolves to
/// nothing, in which case the layer is skipped rather than drawn with a stand-in texture.
pub(super) fn load_grass_layer_image(
    res: &crate::render::MapVfsResource,
    path: &str,
) -> Option<Image> {
    let vfs = res.vfs.as_ref();
    let rgba = load_egw_rgba_image(vfs, path).or_else(|| {
        let shader_img = stock::shader_image_path(&res.shaders, path)?;
        load_egw_rgba_image(vfs, &shader_img)
    })?;
    let mut img = build_texture_image_from_raw(
        rgba.width(),
        rgba.height(),
        rgba.into_raw(),
        TextureFormat::Rgba8UnormSrgb,
        true,
    );
    img.asset_usage = RenderAssetUsages::MAIN_WORLD | RenderAssetUsages::RENDER_WORLD;
    img.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        ..ImageSamplerDescriptor::linear()
    });
    Some(img)
}
