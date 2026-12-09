//! Animated horizon ocean shader (`sky_ocean.wgsl`) for `[world.skybox_3d]` ocean meshes.
//!
//! Renders distant 3D skybox ocean primitives with the same world-scale multi-octave wave
//! spectrum, Beer-Lambert deep scatter, dielectric Fresnel sky reflection, and sun glint as
//! playable `[[world.water]]` surfaces (`q3_enhanced.wgsl`), then dissolves smoothly into
//! `[world.skybox_3d.fog]` at the horizon.

use bevy::asset::uuid_handle;
use bevy::camera::visibility::{NoFrustumCulling, RenderLayers};
use bevy::light::{NotShadowCaster, NotShadowReceiver};
use bevy::pbr::{ExtendedMaterial, MaterialExtension};
use bevy::prelude::*;
use bevy::render::render_resource::{AsBindGroup, ShaderType};
use bevy::shader::ShaderRef;

use super::{SKY_PORTAL_VISTA_LAYER, SkyPortalVistaMesh};
use crate::render::egw_world::EgwWaterSurface;
use crate::render::lighting::MapEntity;
use crate::render::material::{Q3_EXP_IBL, Q3_EXP_WATER_WAVES, Q3EnhancedMaterial};
use crate::render::presets::RenderSettings;
use crate::render::shader_reload::{ShaderKind, register_embedded_shader};

/// Stable handle of the embedded `sky_ocean.wgsl` shader.
pub const SKY_OCEAN_SHADER_HANDLE: Handle<Shader> =
    uuid_handle!("e7601d00-93a1-4b22-8f64-00000000110a");

/// Embedded horizon ocean shader source (WESL).
pub const SKY_OCEAN_SHADER_SOURCE: &str =
    include_str!("../../../assets/shaders/sky_ocean.wgsl");

/// Horizon ocean material extending [`StandardMaterial`] with [`SkyOceanExtension`].
pub type SkyOceanMaterial = ExtendedMaterial<StandardMaterial, SkyOceanExtension>;

/// Uniform block of [`SkyOceanExtension`] (mirrors `SkyOceanUniform` in `sky_ocean.wgsl`).
#[derive(Clone, Copy, Debug, PartialEq, ShaderType, Reflect)]
pub struct SkyOceanUniform {
    /// `x = vista_scale`, `y = water_quality (0..1)`, `zw = portal_origin_xz` (Bevy XZ).
    pub scale_and_origin: Vec4,
    /// `xy = world_origin_xz` (Bevy XZ), `z = fresnel_strength`, `w = ibl_intensity`.
    pub world_origin_and_fresnel: Vec4,
    /// `rgb = linear deep water fog color`, `a = active (> 0.5)`.
    pub water_fog: Vec4,
    /// `rgb = linear sky reflection tint`, `a = ibl_w (0..1)`.
    pub sky_tint: Vec4,
    /// `rgb = authored water surface linear albedo mean`, `a = authored water opacity`.
    pub authored_albedo: Vec4,
    /// `xy = water scroll flow`, `z = exp_waves (0/1)`, `w = flags (bit 0: exp_ibl, bit 1: env_map)`.
    pub flow_and_flags: Vec4,
    /// `rgb = main camera GlobalAmbientLight linear color * brightness`, `a = valid (> 0.5)`.
    pub main_ambient: Vec4,
}

impl Default for SkyOceanUniform {
    fn default() -> Self {
        Self {
            scale_and_origin: Vec4::new(0.0625, 1.0, 0.0, 0.0),
            world_origin_and_fresnel: Vec4::new(0.0, 0.0, 1.0, 1.0),
            water_fog: Vec4::new(0.04, 0.24, 0.30, 1.0),
            sky_tint: Vec4::new(0.45, 0.65, 0.85, 1.0),
            authored_albedo: Vec4::new(0.025, 0.24, 0.30, 0.72),
            flow_and_flags: Vec4::new(0.018, 0.011, 1.0, 3.0),
            main_ambient: Vec4::new(16.5, 22.5, 27.0, 1.0),
        }
    }
}

/// Material extension binding [`SkyOceanUniform`] at slot `100` and the synced playable
/// water diffuse texture/sampler at slots `101..=102`.
#[derive(Asset, AsBindGroup, Reflect, Debug, Clone, Default)]
pub struct SkyOceanExtension {
    #[uniform(100)]
    pub params: SkyOceanUniform,
    #[texture(101)]
    #[sampler(102)]
    pub water_texture: Option<Handle<Image>>,
}

impl MaterialExtension for SkyOceanExtension {
    fn fragment_shader() -> ShaderRef {
        SKY_OCEAN_SHADER_HANDLE.into()
    }

    fn enable_prepass() -> bool {
        false
    }

    fn enable_shadows() -> bool {
        false
    }
}

/// Returns `true` when a 3D skybox vista glTF material name represents an ocean/sea horizon mesh
/// that should render with [`SkyOceanMaterial`] to seamlessly match playable `[[world.water]]`.
#[must_use]
pub fn is_skybox_ocean_material_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.contains("ocean") || lower.contains("sea") || lower.contains("water")
}

/// Spawn one visual-only 3D skybox horizon ocean mesh strictly on [`SKY_PORTAL_VISTA_LAYER`]
/// using [`SkyOceanMaterial`].
pub fn spawn_sky_portal_ocean_mesh(
    commands: &mut Commands,
    mesh: Handle<Mesh>,
    material: Handle<SkyOceanMaterial>,
    transform: Transform,
) -> Entity {
    commands
        .spawn((
            Name::new("SkyPortalOceanMesh"),
            MapEntity,
            SkyPortalVistaMesh,
            Mesh3d(mesh),
            MeshMaterial3d(material),
            transform,
            NotShadowCaster,
            NotShadowReceiver,
            NoFrustumCulling,
            RenderLayers::layer(SKY_PORTAL_VISTA_LAYER),
        ))
        .id()
}

/// Compute mean linear RGBA of an uncompressed `Rgba8UnormSrgb` / `Rgba8Unorm` texture.
/// Compressed BCn textures return `None` because they are sampled directly on the GPU via
/// [`SkyOceanExtension::water_texture`].
fn sample_mean_linear_rgba(image: &Image) -> Option<Vec4> {
    use bevy::render::render_resource::TextureFormat;
    let is_srgb = match image.texture_descriptor.format {
        TextureFormat::Rgba8UnormSrgb => true,
        TextureFormat::Rgba8Unorm => false,
        _ => return None,
    };
    let data = image.data.as_deref()?;
    let px_count = data.len() / 4;
    if px_count == 0 {
        return None;
    }
    let stride = (px_count / 1024).max(1);
    let mut sum = Vec4::ZERO;
    let mut n = 0.0_f32;
    let to_lin = |b: u8| -> f32 {
        let c = f32::from(b) / 255.0;
        if !is_srgb {
            c
        } else if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let mut i = 0usize;
    while i < px_count {
        let off = i * 4;
        sum += Vec4::new(
            to_lin(data[off]),
            to_lin(data[off + 1]),
            to_lin(data[off + 2]),
            f32::from(data[off + 3]) / 255.0,
        );
        n += 1.0;
        i += stride;
    }
    (n > 0.0).then_some(sum / n)
}

/// Keeps every active [`SkyOceanMaterial`] synchronized bit-for-bit with the live playable
/// [`EgwWaterSurface`] [`Q3EnhancedMaterial`] uniforms (`exp_sky_tint`, `exp_water_fog`,
/// `water_tint`, `runtime.z`, `tc_mod_a.xy`, Visual Lab flags, and authored water texture mean)
/// so the horizon ocean always matches the playable ocean across preset/lighting changes.
pub fn sync_sky_ocean_materials_system(
    water_surfaces: Query<&MeshMaterial3d<Q3EnhancedMaterial>, With<EgwWaterSurface>>,
    q3_materials: Res<Assets<Q3EnhancedMaterial>>,
    images: Res<Assets<Image>>,
    render_settings: Option<Res<RenderSettings>>,
    global_ambient: Option<Res<GlobalAmbientLight>>,
    mut sky_oceans: ResMut<Assets<SkyOceanMaterial>>,
    mut cached_authored: Local<Option<(AssetId<Image>, Vec4)>>,
) {
    if sky_oceans.is_empty() {
        return;
    }
    let Some(water_mat_handle) = water_surfaces.iter().next() else {
        return;
    };
    let Some(q3) = q3_materials.get(&water_mat_handle.0) else {
        return;
    };

    let p = &q3.extension.params;
    let water_tex = q3.base.base_color_texture.clone();
    let has_water_tex = water_tex.is_some();
    let base_lin = q3.base.base_color.to_linear();
    let water_tint_rgb = Vec3::new(p.water_tint.x, p.water_tint.y, p.water_tint.z);
    let tint_mix = Vec3::ONE.lerp(water_tint_rgb, 0.35);
    // When `water_texture` is bound on the GPU (supports BC7/BCn & RGBA8 seamlessly), pass the
    // linear base_color * water_tint multiplier so `sky_ocean.wgsl` multiplies the live sampled
    // texel identically to `q3_enhanced.wgsl`. Otherwise fall back to the CPU mean albedo.
    let authored_albedo = if has_water_tex {
        Vec4::new(
            base_lin.red * tint_mix.x,
            base_lin.green * tint_mix.y,
            base_lin.blue * tint_mix.z,
            base_lin.alpha.clamp(0.0, 1.0),
        )
    } else {
        let authored = if let Some(ref tex_handle) = water_tex {
            let id = tex_handle.id();
            if let Some((cached_id, val)) = *cached_authored
                && cached_id == id
            {
                val
            } else if let Some(img) = images.get(id)
                && let Some(mean) = sample_mean_linear_rgba(img)
            {
                *cached_authored = Some((id, mean));
                mean
            } else {
                Vec4::new(0.025, 0.24, 0.30, 0.72)
            }
        } else {
            Vec4::new(base_lin.red, base_lin.green, base_lin.blue, base_lin.alpha)
        };
        let authored_rgb = Vec3::new(
            authored.x * base_lin.red,
            authored.y * base_lin.green,
            authored.z * base_lin.blue,
        ) * tint_mix;
        Vec4::new(
            authored_rgb.x,
            authored_rgb.y,
            authored_rgb.z,
            (authored.w * base_lin.alpha).clamp(0.0, 1.0),
        )
    };

    let exp_flags = p.exp_info.x;
    let exp_ibl = (exp_flags & Q3_EXP_IBL) != 0;
    let exp_waves = (exp_flags & Q3_EXP_WATER_WAVES) != 0;
    let hdr = render_settings
        .as_deref()
        .is_none_or(|s| s.profile().hdr_enabled);
    let env_map_branch = hdr && exp_ibl;
    let mut flag_bits = 0u32;
    if exp_ibl {
        flag_bits |= 1;
    }
    if env_map_branch {
        flag_bits |= 2;
    }
    if has_water_tex {
        flag_bits |= 4;
    }

    let water_quality = p.runtime.z;
    let fresnel_strength = p.water_tint.w;
    let ibl_intensity = p.exp_params.w;
    let water_fog = p.exp_water_fog;
    // Open-horizon ocean always has full outdoor sky visibility (`ibl_w = 1.0`; do NOT copy
    // `p.exp_sky_tint.w`, which is the camera-underwater flag `0.0` above water!).
    let sky_tint = Vec4::new(p.exp_sky_tint.x, p.exp_sky_tint.y, p.exp_sky_tint.z, 1.0);
    let flow_and_flags = Vec4::new(
        p.tc_mod_a.x,
        p.tc_mod_a.y,
        if exp_waves { 1.0 } else { 0.0 },
        flag_bits as f32,
    );
    let main_ambient = if let Some(amb) = global_ambient.as_deref() {
        let lin = amb.color.to_linear();
        Vec4::new(
            lin.red * amb.brightness,
            lin.green * amb.brightness,
            lin.blue * amb.brightness,
            1.0,
        )
    } else {
        Vec4::ZERO
    };

    let ids: Vec<AssetId<SkyOceanMaterial>> = sky_oceans.ids().collect();
    for id in ids {
        let needs_update = sky_oceans.get(id).is_some_and(|m| {
            let cur = &m.extension.params;
            (cur.scale_and_origin.y - water_quality).abs() > 1e-4
                || (cur.world_origin_and_fresnel.z - fresnel_strength).abs() > 1e-4
                || (cur.world_origin_and_fresnel.w - ibl_intensity).abs() > 1e-4
                || cur.water_fog != water_fog
                || cur.sky_tint != sky_tint
                || cur.authored_albedo != authored_albedo
                || cur.flow_and_flags != flow_and_flags
                || cur.main_ambient != main_ambient
                || m.extension.water_texture != water_tex
        });
        if needs_update && let Some(mut mat) = sky_oceans.get_mut(id) {
            let dst = &mut mat.extension.params;
            dst.scale_and_origin.y = water_quality;
            dst.world_origin_and_fresnel.z = fresnel_strength;
            dst.world_origin_and_fresnel.w = ibl_intensity;
            dst.water_fog = water_fog;
            dst.sky_tint = sky_tint;
            dst.authored_albedo = authored_albedo;
            dst.flow_and_flags = flow_and_flags;
            dst.main_ambient = main_ambient;
            mat.extension.water_texture = water_tex.clone();
        }
    }
}

/// Registers the embedded `sky_ocean.wgsl` shader and [`SkyOceanMaterial`] plugin.
#[derive(Debug, Default)]
pub struct SkyOceanMaterialPlugin;

impl Plugin for SkyOceanMaterialPlugin {
    fn build(&self, app: &mut App) {
        register_embedded_shader(
            app,
            &SKY_OCEAN_SHADER_HANDLE,
            "sky_ocean.wgsl",
            "embedded://etgold_client/sky_ocean.wesl",
            ShaderKind::Wesl,
            SKY_OCEAN_SHADER_SOURCE,
        );
        app.add_plugins(MaterialPlugin::<SkyOceanMaterial>::default())
            .add_systems(PostUpdate, sync_sky_ocean_materials_system);
    }
}
