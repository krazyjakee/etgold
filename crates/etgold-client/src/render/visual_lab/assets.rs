//! Visual Lab map-derived runtime assets: [`VisualLabRuntimeAssets`], adaptive Bezier patch
//! tessellation, the local cosmetic PBR sidecar loader ([`sidecar`]), sky-derived IBL cubemap
//! synthesis ([`sky_probe`]), the shared `SkyCeilingMap` GPU texture and the per-map refresh
//! system.

use std::path::PathBuf;
use std::sync::Arc;

use bevy::asset::{AssetId, RenderAssetUsages};
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::prelude::*;
use bevy::render::render_resource::{Extent3d, TextureDimension, TextureFormat, TextureUsages};
use etgold_bsp::{BspMap, DEFAULT_PATCH_SUBDIVISIONS, FaceType};

use super::{CachedEffectiveVisualLab, IblProbeMode, VisualLabConfig, VisualLabDiagnostics};
use crate::bridge::net_loop::raw_map_name;
use crate::render::bsp_loader::{LoadedMapAssets, MapVfsResource};
use crate::render::coords::{et_to_bevy_normal, et_to_bevy_pos};
use crate::render::fog::GlobalFogState;
use crate::render::lighting::{
    DEFAULT_LIGHTMAP_OVERBRIGHT, find_map_sun_light, sun_base_illuminance_from_intensity,
};
use crate::render::presets::RenderSettings;
use crate::render::sky::{
    PrefetchedSkyFarbox, SkyPortalState, egw_worldspawn_sky_shader, select_sky_shader,
};
use crate::vfx::weather::build_weather_ceiling_texture;
use crate::vfx::{HanabiTextureBindGeneration, SkyCeilingMap, WeatherConfig, WeatherKind};

mod sidecar;
mod sky_probe;
#[cfg(test)]
mod tests;

pub use sidecar::{
    ALLOWED_PBR_SIDECAR_SUFFIXES, CosmeticSidecarPacks, PBR_SIDECAR_SUBDIR,
    resolve_cosmetic_sidecar_image, resolve_cosmetic_sidecar_with_packs,
};
pub(crate) use sidecar::{MAX_SIDECAR_FILE_BYTES, SIDECAR_IMAGE_EXTS, safe_sidecar_base};
use sky_probe::synthesize_sky_probe;
pub use sky_probe::{
    IBL_CUBEMAP_FACE_SIZE, build_fallback_hemisphere_cubemap_hdr,
    build_sky_ibl_cubemap_from_farbox_hdr, hdr_sun_radiance_scale,
};

/// Projected patch vertex budget ceiling for adaptive Bezier tessellation.
pub const MAX_ADAPTIVE_PATCH_VERTICES: usize = 250_000;

/// Default linear interior reflection probe bounce radiance for sheltered bunkers/tunnels when
/// no BSP lightgrid is available.
pub const DEFAULT_INTERIOR_PROBE_RADIANCE: Vec3 = Vec3::new(0.08, 0.075, 0.068);

/// Runtime GPU textures and metadata owned by Visual Lab across the active map.
#[derive(Resource, Debug, Clone)]
pub struct VisualLabRuntimeAssets {
    /// Synthesized HDR sky cubemap for `GeneratedEnvironmentMapLight`.
    pub ibl_cubemap: Option<Handle<Image>>,
    /// Which probe mode produced [`Self::ibl_cubemap`].
    pub ibl_mode: IblProbeMode,
    /// Map-matched sky reflection tint (linear RGB) for water Fresnel.
    pub sky_reflect_tint: Vec3,
    /// Map-matched horizon haze tint (linear RGB) for sky atmosphere blending.
    pub sky_horizon_tint: Vec3,
    /// Map-derived warm/cool low-frequency interior reflection probe bounce radiance (linear RGB)
    /// from sheltered BSP lightgrid cells.
    pub interior_probe_radiance: Vec3,
    /// Whether the loaded map defines an explicit `q3map_sun` / `q3map_sunExt`.
    pub has_sun: bool,
    /// Whether the map's sky light represents a night-sky moon (explicit `sunshader` containing
    /// `"moon"` or cool dim night `q3map_sun`).
    pub sun_is_moon: bool,
    /// Raw `q3map_sun` / `q3map_sunExt` intensity for HDR sun-lobe calibration.
    pub sun_intensity: f32,
    /// Normalized direction toward the sun in Bevy Y-up space.
    pub sun_dir_bevy: Vec3,
    /// Normalized direction toward the sun in ET Z-up space.
    pub sun_dir_et: Vec3,
    /// Sun colour (linear RGB).
    pub sun_color_linear: Vec3,
    /// Uploaded `SkyCeilingMap` `Rg16Float` texture (shared with GPU weather).
    pub ceiling_texture: Option<Handle<Image>>,
    /// `(origin_x, origin_z, inv_world_width, inv_world_depth)` for `ceiling_texture`.
    pub ceiling_bounds: Vec4,
    /// Whether `ceiling_texture` contains valid shelter heights for the loaded map.
    pub ceiling_valid: bool,
    /// [`SkyCeilingMap::revision`] last uploaded into [`Self::ceiling_texture`] (`0` before first
    /// upload), shared with `vfx::weather::tick_weather_particles` so each revision is built and
    /// uploaded once instead of twice.
    pub ceiling_revision: u64,
    /// Fallback 1x1 white height texture (`r = 0.5`) so POM/ceiling bindings stay valid.
    pub neutral_fallback: Option<Handle<Image>>,
    /// Active volumetric `FogVolume` entity.
    pub volumetric_volume: Option<Entity>,
    /// Local cosmetic PBR sidecar root directory (`<homepath>/etgold_pbr`).
    pub sidecar_dir: Option<PathBuf>,
    /// Count of cosmetic PBR sidecar textures resolved on the current map.
    pub sidecar_hits: usize,
    /// Map world bounds in Bevy space (used to size `FogVolume`).
    pub world_center_bevy: Vec3,
    pub world_extents_bevy: Vec3,
    /// Added vertices from adaptive water mesh subdivision on the current map.
    pub water_subdivided_vertices: usize,
    /// Number of horizontal water batches on the current map.
    pub water_batches: usize,
    /// Number of water-shaded world batches of any kind on the current map, including
    /// `deformVertexes` oceans that never get wave geometry (drives the water `DepthPrepass`).
    pub water_surface_batches: usize,
    /// Eligible `AlphaMode::Mask` world batches on the current map.
    pub alpha_shadow_batches: usize,
    /// Currently shadow-casting `AlphaMode::Mask` world batches.
    pub alpha_shadow_active: usize,
    /// Active PVS-budgeted volumetric local point lights.
    pub volumetric_local_lights_active: usize,
    /// Detected sunlit tinted/stained-glass surfaces on the current map.
    pub tinted_glass_surfaces: usize,
    /// Active projected stained-glass light cookies.
    pub tinted_glass_cookies: usize,
    /// Whether the active GPU adapter reports hardware ray-query / BVH capability.
    pub rt_supported: bool,
    /// Live VRR smart frame pacing telemetry written by `input::pacing`.
    pub vrr_status: super::diagnostics::VrrTelemetry,
}

impl Default for VisualLabRuntimeAssets {
    fn default() -> Self {
        Self {
            ibl_cubemap: None,
            ibl_mode: IblProbeMode::Off,
            sky_reflect_tint: Vec3::new(0.55, 0.72, 0.88),
            sky_horizon_tint: Vec3::new(0.55, 0.65, 0.78),
            interior_probe_radiance: DEFAULT_INTERIOR_PROBE_RADIANCE,
            has_sun: false,
            sun_is_moon: false,
            sun_intensity: 0.0,
            sun_dir_bevy: Vec3::new(0.4, 0.85, 0.35).normalize(),
            sun_dir_et: Vec3::new(0.45, 0.35, 0.82).normalize(),
            sun_color_linear: Vec3::ONE,
            ceiling_texture: None,
            ceiling_bounds: Vec4::ZERO,
            ceiling_valid: false,
            ceiling_revision: 0,
            neutral_fallback: None,
            volumetric_volume: None,
            sidecar_dir: None,
            sidecar_hits: 0,
            world_center_bevy: Vec3::ZERO,
            world_extents_bevy: Vec3::splat(4096.0),
            water_subdivided_vertices: 0,
            water_batches: 0,
            water_surface_batches: 0,
            alpha_shadow_batches: 0,
            alpha_shadow_active: 0,
            volumetric_local_lights_active: 0,
            tinted_glass_surfaces: 0,
            tinted_glass_cookies: 0,
            rt_supported: false,
            vrr_status: super::diagnostics::VrrTelemetry::default(),
        }
    }
}

/// Computes a safe visual-only Bezier patch subdivision level for `bsp` given
/// `r_expPatchSubdivisions` (`0` = stock `DEFAULT_PATCH_SUBDIVISIONS`, `1` = 1.5x, `2` = 2x).
///
/// Caps the subdivision level automatically on patch-heavy custom maps so projected vertex count
/// stays within [`MAX_ADAPTIVE_PATCH_VERTICES`], preventing OOM or map-load stalls. Never affects
/// `etgold-physics::ClipMap` collision tessellation.
#[must_use]
pub fn adaptive_patch_subdivisions(bsp: &BspMap, tier: u8) -> usize {
    let base = DEFAULT_PATCH_SUBDIVISIONS.max(1);
    let desired = match tier {
        0 => return base,
        1 => (base * 3).div_ceil(2),
        _ => base * 2,
    };

    // Estimate total 3x3 Bezier sub-patches across all Patch faces in the BSP.
    let mut subpatch_count: usize = 0;
    for face in &bsp.faces {
        if face.face_type != FaceType::Patch {
            continue;
        }
        let w = usize::try_from(face.patch_width).unwrap_or(0);
        let h = usize::try_from(face.patch_height).unwrap_or(0);
        if w >= 3 && h >= 3 {
            subpatch_count = subpatch_count.saturating_add(((w - 1) / 2) * ((h - 1) / 2));
        }
    }
    if subpatch_count == 0 {
        return desired;
    }

    let mut level = desired;
    while level > base {
        let verts_per_subpatch = (level + 1).saturating_mul(level + 1);
        let projected = subpatch_count.saturating_mul(verts_per_subpatch);
        if projected <= MAX_ADAPTIVE_PATCH_VERTICES {
            break;
        }
        level -= 1;
    }
    level.max(base)
}

/// Ensures the 1x1 neutral fallback texture (`r=128, g=128, b=128, a=255`) exists.
pub fn ensure_neutral_fallback_image(
    runtime: &mut VisualLabRuntimeAssets,
    images: &mut Assets<Image>,
) -> Handle<Image> {
    if let Some(h) = &runtime.neutral_fallback {
        return h.clone();
    }
    let mut image = Image::new(
        Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        vec![128, 128, 128, 255],
        TextureFormat::Rgba8Unorm,
        RenderAssetUsages::default(),
    );
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some("etgold_visual_lab_neutral".to_owned()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        ..default()
    });
    let handle = images.add(image);
    runtime.neutral_fallback = Some(handle.clone());
    handle
}

/// Hue-preserving overbright linear decode for a lightgrid RGB8 colour (matching ET's
/// `R_ColorShiftLightingBytes` at `DEFAULT_LIGHTMAP_OVERBRIGHT`), used to calibrate interior
/// reflection probe radiance so warm tungsten bunkers stay warm and cool moonlit bunkers cool.
#[inline]
fn lightgrid_rgb8_to_linear(rgb: [u8; 3]) -> Vec3 {
    let mut c = Vec3::new(
        f32::from(rgb[0]) * DEFAULT_LIGHTMAP_OVERBRIGHT / 255.0,
        f32::from(rgb[1]) * DEFAULT_LIGHTMAP_OVERBRIGHT / 255.0,
        f32::from(rgb[2]) * DEFAULT_LIGHTMAP_OVERBRIGHT / 255.0,
    );
    let max_c = c.max_element();
    if max_c > 1.0 {
        c /= max_c;
    }
    let to_lin = |v: f32| v.clamp(0.0, 1.0).powf(2.2);
    Vec3::new(to_lin(c.x), to_lin(c.y), to_lin(c.z))
}

/// Derives a map-matched warm/cool low-frequency **interior reflection probe bounce radiance**
/// (linear RGB) from sheltered/indoor BSP `LUMP_LIGHTGRID` cells so metallic surfaces inside
/// dark bunkers and tunnels reflect the bunker's ambient lighting instead of turning pitch black
/// or leaking outdoor daytime sky reflections.
///
/// Prefers cells explicitly sheltered beneath `ceiling` (`SkyCeilingMap`) when available, falling
/// back to the lower-luminance indoor subset of the lightgrid (excluding solid/unlit zero voxels).
#[must_use]
pub fn derive_interior_probe_radiance(bsp: &BspMap, ceiling: Option<&SkyCeilingMap>) -> Vec3 {
    let grid = &bsp.light_grid;
    if grid.cells.is_empty() {
        return DEFAULT_INTERIOR_PROBE_RADIANCE;
    }
    let [bx, by, bz] = grid.bounds;
    let total = grid.cells.len();
    let step = (total / 512).max(1);
    let has_ceiling = ceiling.is_some_and(|c| c.dimensions().0 > 0 && c.dimensions().1 > 0);
    let lum_w = Vec3::new(0.2126, 0.7152, 0.0722);

    let mut sheltered_sum = Vec3::ZERO;
    let mut sheltered_count = 0.0_f32;
    let mut dim_sum = Vec3::ZERO;
    let mut dim_count = 0.0_f32;
    let mut all_sum = Vec3::ZERO;
    let mut all_count = 0.0_f32;

    let slice_xy = bx.saturating_mul(by).max(1);
    for idx in (0..total).step_by(step) {
        let cell = &grid.cells[idx];
        // Skip solid/unlit zero voxels inside walls so they never pull the probe to pure black.
        if cell.ambient == [0, 0, 0] && cell.directed == [0, 0, 0] {
            continue;
        }
        let amb = lightgrid_rgb8_to_linear(cell.ambient) * 0.5;
        let dir = lightgrid_rgb8_to_linear(cell.directed);
        let bounce = amb + dir * 0.22;
        let lum = bounce.dot(lum_w);
        all_sum += bounce;
        all_count += 1.0;

        if lum <= 0.32 {
            dim_sum += bounce;
            dim_count += 1.0;
        }

        if has_ceiling
            && bx > 0
            && by > 0
            && bz > 0
            && let Some(c) = ceiling
        {
            let gz = idx / slice_xy;
            let rem = idx % slice_xy;
            let gy = rem / bx;
            let gx = rem % bx;
            let et_pos = grid.origin
                + glam::Vec3::new(
                    gx as f32 * grid.cell_size.x,
                    gy as f32 * grid.cell_size.y,
                    gz as f32 * grid.cell_size.z,
                );
            let bevy_pos = et_to_bevy_pos(et_pos);
            // Require meaningful roof clearance (> 16 units below ceiling) so courtyard ground
            // cells don't count as sheltered bunker interiors.
            if c.ceiling_height_at(bevy_pos.x, bevy_pos.z)
                .is_some_and(|cy| bevy_pos.y < cy - 16.0)
            {
                sheltered_sum += bounce;
                sheltered_count += 1.0;
            }
        }
    }

    let raw = if sheltered_count >= 2.0 {
        sheltered_sum / sheltered_count
    } else if dim_count >= 1.0 {
        dim_sum / dim_count
    } else if all_count >= 1.0 {
        all_sum / all_count
    } else {
        return DEFAULT_INTERIOR_PROBE_RADIANCE;
    };
    // Calibrate into subtle low-frequency reflection bounce range while preserving warm/cool hue.
    (raw * 0.42).clamp(Vec3::splat(0.025), Vec3::splat(0.28))
}

/// Staging buffer for in-place `render_queue.write_texture` uploads into the persistent
/// `SkyCeilingMap` `Rg16Float` texture (`VisualLabRuntimeAssets::ceiling_texture`), avoiding
/// `Assets<Image>::get_mut` re-extraction and bind-group churn across map loads and `.egw`
/// sky-ceiling recenters.
#[derive(Resource, Debug, Default)]
pub struct SkyCeilingTextureStaging {
    handle_id: Option<AssetId<Image>>,
    width: u32,
    height: u32,
    bytes: Vec<u8>,
    generation: u64,
    use_gpu_queue: bool,
}

impl SkyCeilingTextureStaging {
    /// Enables or disables the `RenderApp` `render_queue.write_texture` upload path.
    pub(crate) fn set_use_gpu_queue(&mut self, enabled: bool) {
        self.use_gpu_queue = enabled;
    }

    fn stage(&mut self, handle_id: AssetId<Image>, width: u32, height: u32, bytes: Vec<u8>) {
        self.handle_id = Some(handle_id);
        self.width = width;
        self.height = height;
        self.bytes = bytes;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Snapshot of staged ceiling texture upload for `ExtractSchedule`.
    #[must_use]
    pub(crate) fn staged(&self) -> (u64, Option<AssetId<Image>>, u32, u32, &[u8]) {
        (
            self.generation,
            self.handle_id,
            self.width,
            self.height,
            &self.bytes,
        )
    }
}

/// Local state tracked across frames by [`refresh_visual_lab_map_assets_system`].
#[derive(Default)]
pub struct MapAssetsRefreshState {
    last_bsp: Option<usize>,
    last_ceiling_dims: (usize, usize),
    last_ceiling_rev: Option<u64>,
    ibl_bsp: Option<usize>,
    last_raw_map_name: Option<String>,
    cached_map_stem: String,
}

/// Resolves Visual Lab sun parameters `(has_sun, sun_intensity, sun_dir_et, sun_dir_bevy,
/// sun_color_linear)` for an `.egw` world's [`etgold_bsp::EgwSunLight`] (matching
/// `egw_world::apply_egw_sun_light`, with optional fallback to the sky shader's `q3map_sun`
/// direction if the manifest direction is degenerate).
fn resolve_egw_sun_params(
    egw_sun: &etgold_bsp::EgwSunLight,
    sky_sun: Option<etgold_shader::SunLightDef>,
) -> (bool, f32, Vec3, Vec3, Vec3) {
    let defaults = etgold_bsp::EgwSunLight::default();
    let intensity = if egw_sun.intensity.is_finite() && egw_sun.intensity >= 0.0 {
        egw_sun.intensity
    } else {
        defaults.intensity
    };
    if intensity <= 0.0 {
        return (
            false,
            0.0,
            Vec3::new(0.45, 0.35, 0.82).normalize(),
            Vec3::new(0.4, 0.85, 0.35).normalize(),
            Vec3::new(0.95, 0.92, 0.85),
        );
    }
    let incoming_raw = glam::Vec3::from_array(egw_sun.direction);
    let dir_et = if incoming_raw.is_finite() && incoming_raw.length_squared() > 1e-12 {
        -incoming_raw.normalize()
    } else if let Some(sun) = sky_sun {
        sun.sun_direction_zup()
    } else {
        -glam::Vec3::from_array(defaults.direction).normalize()
    };
    let dir_bevy = et_to_bevy_normal(dir_et).normalize_or(Vec3::Y);
    let mut color = std::array::from_fn(|i| {
        let v = egw_sun.color[i];
        if v.is_finite() {
            v.max(0.0)
        } else {
            defaults.color[i]
        }
    });
    let max_c = color[0].max(color[1]).max(color[2]);
    if max_c > 1.0 {
        color[0] /= max_c;
        color[1] /= max_c;
        color[2] /= max_c;
    }
    // `.egw` daylight `intensity` (~2.0–2.5) carries full real-time sunlight with no baked
    // lightmaps; map it into the Q3 `q3map_sun` daylight range (~150–190) so the HDR IBL solar
    // disk matches stock sunlit maps instead of saturating the `16.0` HDR clamp.
    (
        true,
        intensity * 75.0,
        Vec3::new(dir_et.x, dir_et.y, dir_et.z),
        dir_bevy,
        Vec3::from_array(color),
    )
}

/// Refreshes Visual Lab map-derived GPU resources (sky IBL cubemap, `SkyCeilingMap` GPU texture,
/// sun/horizon hints, and custom-map diagnostics) whenever a new BSP or weather ceiling loads.
///
/// The sky probe (farbox decode + cubemap synthesis) is built only while Visual Lab is
/// effectively active, lazily on the frame it is switched on: with `r_expEnabled 0` / Classic a
/// map load costs nothing extra.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn refresh_visual_lab_map_assets_system(
    loaded_map: Res<LoadedMapAssets>,
    vfs_res: Option<Res<MapVfsResource>>,
    fog_state: Res<GlobalFogState>,
    portal_state: Res<SkyPortalState>,
    (weather, ceiling, mut bind_gen): (
        Option<Res<WeatherConfig>>,
        Option<Res<SkyCeilingMap>>,
        Option<ResMut<HanabiTextureBindGeneration>>,
    ),
    mut prefetched_sky: Option<ResMut<PrefetchedSkyFarbox>>,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    (mut images, mut scene_staging, mut ceiling_staging): (
        ResMut<Assets<Image>>,
        Option<ResMut<crate::render::material::Q3GlobalSceneTextureStaging>>,
        Option<ResMut<SkyCeilingTextureStaging>>,
    ),
    mut runtime: ResMut<VisualLabRuntimeAssets>,
    mut diag: ResMut<VisualLabDiagnostics>,
    mut state: Local<MapAssetsRefreshState>,
) {
    // Only borrow `runtime` mutably when something actually changes: a blanket `&mut` here marked
    // `VisualLabRuntimeAssets` changed every frame, defeating `sync_visual_lab_materials_system`'s
    // change-detection early-out (every material rewritten per frame, even with Visual Lab off).
    if runtime.neutral_fallback.is_none() {
        let _ = ensure_neutral_fallback_image(&mut runtime, &mut images);
    }

    let ceiling_dims = ceiling.as_ref().map_or((0, 0), |c| c.dimensions());
    let ceiling_rev = ceiling.as_deref().map(SkyCeilingMap::revision);
    let bsp_ptr = loaded_map.bsp.as_ref().map(|b| Arc::as_ptr(b) as usize);
    let bsp_changed = bsp_ptr != state.last_bsp;
    // The ceiling map is inserted once per map load (or recentered on `.egw` worlds): re-upload
    // on insert, revision change, or removal, skipping duplicate texture builds when
    // `tick_weather_particles` already uploaded this exact revision.
    let ceiling_changed = ceiling_dims != state.last_ceiling_dims
        || ceiling_rev != state.last_ceiling_rev
        || ceiling.as_ref().is_some_and(|c| c.is_changed());

    // Share a single persistent fixed-size `Rg16Float` GPU ceiling texture (`ImageFilterMode::Nearest`,
    // `RenderAssetUsages::RENDER_WORLD`) with GPU weather precipitation, updating pixels in-place
    // via `images.get_mut` so `bevy_hanabi`'s cached `@group(2)` bind group never dangles across
    // map loads or `.egw` sky-ceiling recenters.
    if ceiling_changed {
        state.last_ceiling_dims = ceiling_dims;
        state.last_ceiling_rev = ceiling_rev;
        let already_uploaded = ceiling_rev.is_some_and(|r| r != 0 && runtime.ceiling_revision == r)
            && runtime
                .ceiling_texture
                .as_ref()
                .is_some_and(|h| images.contains(h));
        if !already_uploaded {
            let (mut img, bounds) = match ceiling.as_deref() {
                Some(c) => build_weather_ceiling_texture(c),
                None => build_weather_ceiling_texture(&SkyCeilingMap::empty()),
            };
            img.texture_descriptor.usage =
                TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST;
            img.asset_usage = RenderAssetUsages::all();
            let valid = bounds.z > 0.0 && bounds.w > 0.0;
            if valid {
                if let Some(handle) = runtime.ceiling_texture.as_ref()
                    && images.contains(handle)
                {
                    if let Some(staging) = ceiling_staging.as_deref_mut()
                        && staging.use_gpu_queue
                        && let Some(bytes) = img.data.take()
                    {
                        staging.stage(
                            handle.id(),
                            img.texture_descriptor.size.width,
                            img.texture_descriptor.size.height,
                            bytes,
                        );
                    } else if let Some(mut slot) = images.get_mut(handle) {
                        *slot = img;
                    }
                } else {
                    runtime.ceiling_texture = Some(images.add(img));
                }
                runtime.ceiling_bounds = bounds;
                runtime.ceiling_valid = true;
                runtime.ceiling_revision = ceiling_rev.unwrap_or(0);
                crate::render::material::write_q3_global_scene_ceiling_bounds_staged(
                    &mut images,
                    scene_staging.as_deref_mut(),
                    bounds,
                );
                if let Some(bind_gen) = bind_gen.as_deref_mut() {
                    bind_gen.bump();
                }
            } else {
                if let Some(handle) = runtime.ceiling_texture.as_ref()
                    && images.contains(handle)
                {
                    if let Some(staging) = ceiling_staging.as_deref_mut()
                        && staging.use_gpu_queue
                        && let Some(bytes) = img.data.take()
                    {
                        staging.stage(
                            handle.id(),
                            img.texture_descriptor.size.width,
                            img.texture_descriptor.size.height,
                            bytes,
                        );
                    } else if let Some(mut slot) = images.get_mut(handle) {
                        *slot = img;
                    }
                    if let Some(bind_gen) = bind_gen.as_deref_mut() {
                        bind_gen.bump();
                    }
                }
                runtime.ceiling_bounds = Vec4::ZERO;
                runtime.ceiling_valid = false;
                runtime.ceiling_revision = ceiling_rev.unwrap_or(0);
                crate::render::material::write_q3_global_scene_ceiling_bounds_staged(
                    &mut images,
                    scene_staging.as_deref_mut(),
                    Vec4::ZERO,
                );
            }
        }
        if let Some(bsp) = loaded_map.bsp.as_deref() {
            let next_probe = derive_interior_probe_radiance(bsp, ceiling.as_deref());
            if runtime.interior_probe_radiance != next_probe {
                runtime.interior_probe_radiance = next_probe;
            }
        }
    }

    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    let need_sky_probe = eff.ibl || eff.sky_atmosphere;
    let want_ibl = need_sky_probe && bsp_ptr.is_some() && state.ibl_bsp != bsp_ptr;
    if !bsp_changed && !want_ibl {
        return;
    }
    state.last_bsp = bsp_ptr;

    let Some(bsp) = loaded_map.bsp.as_ref() else {
        runtime.ibl_cubemap = None;
        runtime.ibl_mode = IblProbeMode::Off;
        runtime.interior_probe_radiance = DEFAULT_INTERIOR_PROBE_RADIANCE;
        runtime.has_sun = false;
        runtime.sun_is_moon = false;
        runtime.sun_intensity = 0.0;
        state.ibl_bsp = None;
        state.last_raw_map_name = None;
        state.cached_map_stem.clear();
        *diag = VisualLabDiagnostics::default();
        return;
    };

    if state.last_raw_map_name.as_deref() != loaded_map.map_name.as_deref() {
        state.last_raw_map_name = loaded_map.map_name.clone();
        state.cached_map_stem = loaded_map
            .map_name
            .as_deref()
            .map(raw_map_name)
            .unwrap_or_default();
    }

    let sky_def = vfs_res.as_ref().and_then(|res| {
        select_sky_shader(bsp, &res.shaders).or_else(|| {
            loaded_map
                .egw
                .is_some()
                .then(|| egw_worldspawn_sky_shader(bsp, &res.shaders))
                .flatten()
        })
    });

    if bsp_changed {
        // Compute world bounds in Bevy Y-up space for volumetric FogVolume sizing.
        if let Some(ws) = bsp.worldspawn_model() {
            let min_b = crate::render::coords::et_to_bevy_pos(ws.mins);
            let max_b = crate::render::coords::et_to_bevy_pos(ws.maxs);
            let lo = min_b.min(max_b);
            let hi = min_b.max(max_b);
            runtime.world_center_bevy = (lo + hi) * 0.5;
            runtime.world_extents_bevy = (hi - lo).max(Vec3::splat(512.0));
        }

        let sun_def = vfs_res
            .as_ref()
            .and_then(|res| find_map_sun_light(bsp, &res.shaders))
            .or_else(|| sky_def.as_ref().and_then(|def| def.sun_light));
        let sun_shader_name = vfs_res
            .as_ref()
            .and_then(|res| crate::render::lighting::find_map_sun_shader(bsp, &res.shaders))
            .or_else(|| sky_def.as_ref().and_then(|def| def.sun_shader.as_deref()));
        let (has_sun, sun_intensity, sun_dir_et, sun_dir_bevy, sun_color_linear) =
            if let Some(egw) = loaded_map.egw.as_deref() {
                resolve_egw_sun_params(&egw.manifest.sun, sun_def)
            } else if let Some(sun) = sun_def {
                let dir_et = sun.sun_direction_zup();
                let dir_bevy = et_to_bevy_normal(dir_et).normalize_or(Vec3::Y);
                let max_c = sun.color.x.max(sun.color.y).max(sun.color.z).max(1e-4);
                let norm = if max_c > 1.0 {
                    sun.color / max_c
                } else {
                    sun.color
                };
                let lin = Color::srgb(
                    norm.x.clamp(0.0, 1.0),
                    norm.y.clamp(0.0, 1.0),
                    norm.z.clamp(0.0, 1.0),
                )
                .to_linear();
                (
                    true,
                    if sun.intensity.is_finite() {
                        sun.intensity.max(0.0)
                    } else {
                        150.0
                    },
                    Vec3::new(dir_et.x, dir_et.y, dir_et.z),
                    dir_bevy,
                    Vec3::new(lin.red, lin.green, lin.blue),
                )
            } else {
                (
                    false,
                    0.0,
                    Vec3::new(0.45, 0.35, 0.82).normalize(),
                    Vec3::new(0.4, 0.85, 0.35).normalize(),
                    Vec3::new(0.95, 0.92, 0.85),
                )
            };
        let sun_is_moon = has_sun
            && (sun_shader_name.is_some_and(|s| s.to_ascii_lowercase().contains("moon"))
                || (sun_base_illuminance_from_intensity(sun_intensity) < 1050.0
                    && sun_color_linear.z > sun_color_linear.x * 1.15));
        runtime.has_sun = has_sun;
        runtime.sun_is_moon = sun_is_moon;
        runtime.sun_intensity = sun_intensity;
        runtime.sun_dir_et = sun_dir_et;
        runtime.sun_dir_bevy = sun_dir_bevy;
        runtime.sun_color_linear = sun_color_linear;
        runtime.interior_probe_radiance = derive_interior_probe_radiance(bsp, ceiling.as_deref());

        // The previous map's probe is stale: rebuilt below if Visual Lab is active, otherwise
        // on the frame it is switched on.
        let defaults = VisualLabRuntimeAssets::default();
        runtime.ibl_cubemap = None;
        runtime.ibl_mode = IblProbeMode::Off;
        runtime.sky_reflect_tint = defaults.sky_reflect_tint;
        runtime.sky_horizon_tint = defaults.sky_horizon_tint;
        state.ibl_bsp = None;
    }

    if need_sky_probe && state.ibl_bsp != bsp_ptr {
        state.ibl_bsp = bsp_ptr;
        synthesize_sky_probe(
            bsp,
            vfs_res.as_deref(),
            sky_def.as_ref(),
            prefetched_sky.as_deref_mut(),
            &fog_state,
            &mut images,
            &mut runtime,
        );
    }

    let patch_count = bsp
        .faces
        .iter()
        .filter(|f| f.face_type == FaceType::Patch)
        .count();
    let patch_subdivisions_used = adaptive_patch_subdivisions(bsp, eff.patch_subdivisions);

    diag.map_name.clone_from(&state.cached_map_stem);
    diag.has_sky_shader = sky_def.is_some();
    diag.has_farbox = runtime.ibl_mode == IblProbeMode::FarboxCubemap;
    diag.has_sky_portal = portal_state.effective().is_some();
    diag.has_sun = runtime.has_sun;
    diag.has_fog = fog_state.map.is_some();
    diag.has_water_fog = fog_state.water.is_some();
    diag.has_lightgrid = !bsp.light_grid.is_empty();
    diag.weather_kind = weather.as_ref().map_or(WeatherKind::None, |w| w.kind);
    diag.patch_count = patch_count;
    diag.patch_subdivisions_used = patch_subdivisions_used;
    diag.ibl_mode = if eff.ibl {
        runtime.ibl_mode
    } else {
        IblProbeMode::Off
    };
    diag.sidecar_dir = runtime.sidecar_dir.as_ref().map_or_else(
        || "<homepath>/etgold_pbr".to_owned(),
        |p| p.display().to_string(),
    );
    diag.sidecar_hits = runtime.sidecar_hits;
}
