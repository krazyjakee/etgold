//! Visual Lab live material sync: experimental shader flags, uniforms
//! and shared textures across every [`Q3EnhancedMaterial`].

use bevy::prelude::*;

use super::{
    CachedEffectiveVisualLab, EffectiveVisualLab, VisualLabConfig, VisualLabRuntimeAssets,
    ensure_neutral_fallback_image, foliage_sway_vector,
};
use crate::render::bsp_loader::{LoadedMapAssets, MapVfsResource, TextureCache};
use crate::render::characters::MdmBonePaletteAtlas;
use crate::render::fog::GlobalFogState;
use crate::render::lighting::{low_sun_hybrid_scale, sun_base_illuminance_from_intensity};
use crate::render::material::{
    Q3_EXP_AERIAL_PERSPECTIVE, Q3_EXP_CHARACTER_LIGHTING, Q3_EXP_FOLIAGE_BACKLIGHT,
    Q3_EXP_FOLIAGE_SWAY, Q3_EXP_HYBRID_SUN, Q3_EXP_IBL, Q3_EXP_LIGHTMAP_AO,
    Q3_EXP_MATERIAL_REALISM, Q3_EXP_MICRO_DETAIL, Q3_EXP_POM, Q3_EXP_UNDERWATER_CAUSTICS,
    Q3_EXP_WATER_DEPTH, Q3_EXP_WATER_SSR, Q3_EXP_WATER_WAVES, Q3_EXP_WEATHER_RAIN,
    Q3_EXP_WEATHER_SNOW, Q3_FLAG_IS_WATER, Q3_FLAG_POLYGON_OFFSET, Q3_META_ALLOW_FOLIAGE_BACKLIGHT,
    Q3_META_ALLOW_FOLIAGE_SWAY, Q3_META_ALLOW_MICRO_DETAIL, Q3_META_ALLOW_POM, Q3_META_BAKED_METAL,
    Q3_META_CHARACTER, Q3EnhancedMaterial,
};
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::vfx::{WeatherConfig, WeatherKind};

#[cfg(test)]
mod tests;

/// Experimental shader bits owned (set and cleared) by [`sync_visual_lab_materials_system`].
///
/// `Q3_EXP_DIR_LIGHTGRID` is deliberately excluded: it is owned per material by the dynamic
/// lightgrid and first-person viewmodel systems (the viewmodel is always lightgrid-shaded, even
/// with Visual Lab off), so the material sync never sets or clears it.
const VISUAL_LAB_SYNC_EXP_FLAGS: u32 = Q3_EXP_IBL
    | Q3_EXP_MICRO_DETAIL
    | Q3_EXP_POM
    | Q3_EXP_WEATHER_RAIN
    | Q3_EXP_WEATHER_SNOW
    | Q3_EXP_FOLIAGE_SWAY
    | Q3_EXP_FOLIAGE_BACKLIGHT
    | Q3_EXP_WATER_DEPTH
    | Q3_EXP_UNDERWATER_CAUSTICS
    | Q3_EXP_WATER_WAVES
    | Q3_EXP_LIGHTMAP_AO
    | Q3_EXP_HYBRID_SUN
    | Q3_EXP_MATERIAL_REALISM
    | Q3_EXP_CHARACTER_LIGHTING
    | Q3_EXP_AERIAL_PERSPECTIVE
    | Q3_EXP_WATER_SSR;

/// State remembered by [`sync_visual_lab_materials_system`] between runs.
#[derive(Debug, Default)]
pub struct VisualLabMaterialSyncState {
    /// Inputs of the last pass (`None` before the first run).
    key: Option<VisualLabMaterialSyncKey>,
    /// Whether any material may still carry Visual Lab state (bits, metallic boost).
    applied: bool,
    /// Pre-boost `metallic` of every baked-metal material the IBL boost raised.
    boosted_metallic: std::collections::HashMap<AssetId<Q3EnhancedMaterial>, f32>,
}

/// Material-relevant inputs remembered by [`sync_visual_lab_materials_system`] so live diagnostic
/// counter updates on [`VisualLabRuntimeAssets`] (e.g. `alpha_shadow_active`,
/// `volumetric_local_lights_active`, `tinted_glass_cookies`) never trigger an O(N) material rescan.
#[derive(Debug, Clone, Copy, PartialEq)]
struct VisualLabMaterialSyncKey {
    eff: EffectiveVisualLab,
    preset: VisualPreset,
    water_fx: bool,
    weather_kind: WeatherKind,
    /// Quantized to 0.1 steps so continuous weather gust ramps do not re-upload every material
    /// in the map every frame.
    weather_intensity_tenths: u32,
    /// Foliage sway vector ([`foliage_sway_vector`], already rounded to coarse steps), zero
    /// while `r_expFoliage` is off.
    foliage_sway_bits: [u32; 2],
    underwater: bool,
    water_fog_bits: [u32; 4],
    ceiling_valid: bool,
    ceiling_image: Option<AssetId<Image>>,
    ceiling_bounds_bits: [u32; 4],
    sky_reflect_tint_bits: [u32; 3],
    interior_probe_radiance_bits: [u32; 3],
    has_sun: bool,
    sun_intensity_bits: u32,
    sun_dir_bevy_bits: [u32; 3],
    map_fog_ext_bits: u32,
    is_egw: bool,
}

#[inline]
fn vec3_bits(v: Vec3) -> [u32; 3] {
    [v.x.to_bits(), v.y.to_bits(), v.z.to_bits()]
}

#[inline]
fn vec4_bits(v: Vec4) -> [u32; 4] {
    [v.x.to_bits(), v.y.to_bits(), v.z.to_bits(), v.w.to_bits()]
}

/// Per-material Visual Lab values written by the material sync (everything it owns).
#[derive(Debug, Clone, PartialEq)]
struct VisualLabMaterialTarget {
    exp_flags: u32,
    metallic: f32,
    exp_params: Vec4,
    exp_sky_tint: Vec4,
    exp_sun_dir: Vec4,
    exp_wind: Vec4,
    exp_water_fog: Vec4,
    exp_ceiling_bounds: Vec4,
    exp_interior_probe: Vec4,
    realism_scalars: Vec3,
    ceiling_texture: Option<Handle<Image>>,
}

impl VisualLabMaterialTarget {
    fn current(mat: &Q3EnhancedMaterial) -> Self {
        let p = &mat.extension.params;
        Self {
            exp_flags: p.exp_info.x,
            metallic: mat.base.metallic,
            exp_params: p.exp_params,
            exp_sky_tint: p.exp_sky_tint,
            exp_sun_dir: p.exp_sun_dir,
            exp_wind: p.exp_wind,
            exp_water_fog: p.exp_water_fog,
            exp_ceiling_bounds: p.exp_ceiling_bounds,
            exp_interior_probe: p.exp_interior_probe,
            realism_scalars: Vec3::new(p.fade_params.w, p.base_tc_offset.z, p.base_tc_offset.w),
            ceiling_texture: mat.extension.ceiling_texture.clone(),
        }
    }

    fn write(self, mat: &mut Q3EnhancedMaterial) {
        let p = &mut mat.extension.params;
        p.exp_info.x = self.exp_flags;
        p.exp_params = self.exp_params;
        p.exp_sky_tint = self.exp_sky_tint;
        p.exp_sun_dir = self.exp_sun_dir;
        p.exp_wind = self.exp_wind;
        p.exp_water_fog = self.exp_water_fog;
        p.exp_ceiling_bounds = self.exp_ceiling_bounds;
        p.exp_interior_probe = self.exp_interior_probe;
        p.fade_params.w = self.realism_scalars.x;
        p.base_tc_offset.z = self.realism_scalars.y;
        p.base_tc_offset.w = self.realism_scalars.z;
        mat.extension.ceiling_texture = self.ceiling_texture;
        mat.base.metallic = self.metallic;
    }
}

/// Pending POM height maps generated per frame after `r_expPom` is switched on mid-map
/// (bounded so the toggle never stalls a frame on texture-heavy custom maps).
const POM_LAZY_HEIGHTS_PER_FRAME: usize = 4;

/// CPU reference of `q3_ibl_local_weight` luminance term in `q3_enhanced.wgsl`: the
/// `[0, 1]` weight of the sky environment probe at a fragment whose normalized baked light
/// (lightmap / vertex light / lightgrid, `1.0` = full bright) is `baked`; `None` (no baked light
/// data) keeps the full probe. Dark interiors get (almost) no sky reflection, sunlit outdoor
/// surfaces all of it.
#[cfg(test)]
#[must_use]
pub fn ibl_local_weight(baked: Option<Vec3>) -> f32 {
    let Some(baked) = baked else {
        return 1.0;
    };
    let lum = baked.max(Vec3::ZERO).dot(Vec3::new(0.2126, 0.7152, 0.0722));
    let t = ((lum - 0.01) / (0.35 - 0.01)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Depth (Quake units) below a solid `SkyCeilingMap` roof at which outdoor sky IBL begins
/// transitioning to sheltered interior reflection bounce.
#[cfg(test)]
pub const IBL_SHELTER_START_DEPTH: f32 = 12.0;

/// Depth (Quake units) below a solid `SkyCeilingMap` roof at which outdoor sky IBL is fully
/// suppressed and replaced by local interior probe bounce.
#[cfg(test)]
pub const IBL_SHELTER_FULL_DEPTH: f32 = 48.0;

/// CPU reference of `q3_ibl_shelter_factor` in `q3_enhanced.wgsl`: returns `1.0` for
/// open-sky / exposed surfaces (`valid < 0.5` or within [`IBL_SHELTER_START_DEPTH`] of the column
/// roof), transitioning smoothly to `0.0` once [`IBL_SHELTER_FULL_DEPTH`] units below a solid roof
/// so brightly lamp-lit metallic fixtures inside bunkers never reflect the outdoor daytime sky.
#[cfg(test)]
#[must_use]
pub fn ibl_shelter_factor(ceiling_y: f32, valid: f32, surface_y: f32) -> f32 {
    if valid < 0.5 || !ceiling_y.is_finite() || !surface_y.is_finite() {
        return 1.0;
    }
    let depth_below = ceiling_y - surface_y;
    let t = ((depth_below - IBL_SHELTER_START_DEPTH)
        / (IBL_SHELTER_FULL_DEPTH - IBL_SHELTER_START_DEPTH))
        .clamp(0.0, 1.0);
    1.0 - t * t * (3.0 - 2.0 * t)
}

/// Combined outdoor sky IBL weight: multiplies local baked-light luminance weight
/// ([`ibl_local_weight`]) by the `SkyCeilingMap` shelter factor ([`ibl_shelter_factor`]).
#[cfg(test)]
#[must_use]
pub fn ibl_local_weight_with_shelter(
    baked: Option<Vec3>,
    ceiling_sample: Option<(f32, f32)>,
    surface_y: f32,
) -> f32 {
    let lum_w = ibl_local_weight(baked);
    let shelter =
        ceiling_sample.map_or(1.0, |(cy, valid)| ibl_shelter_factor(cy, valid, surface_y));
    lum_w * shelter
}

/// Classic hardcoded water Fresnel reflection albedo (`q3_enhanced.wgsl`, linear), used with IBL
/// off.
const CLASSIC_WATER_SKY_REFLECT: Vec3 = Vec3::new(0.55, 0.72, 0.88);

/// Probe luminance (linear) treated as a full-brightness daylight sky by
/// [`water_sky_reflect_albedo`]; dimmer probes reflect proportionally darker (down to
/// [`WATER_SKY_REFLECT_MIN_BRIGHTNESS`]).
const WATER_SKY_REFLECT_DAYLIGHT_LUM: f32 = 0.12;

/// Floor of the relative brightness of the IBL water reflection (night / overcast probes).
const WATER_SKY_REFLECT_MIN_BRIGHTNESS: f32 = 0.35;

/// Water Fresnel reflection *albedo* (`exp_sky_tint.rgb`) derived from the sky probe's
/// average linear *radiance* `probe`.
///
/// The water shader mixes this albedo into the base colour before baked lighting, exactly like
/// the classic [`CLASSIC_WATER_SKY_REFLECT`] constant, so a raw probe average (farbox texels are
/// display radiance: `~0.05..0.3` linear) is far too dark there and flattens the Fresnel band to
/// the water's own grey (battery's 8x8 slate `wurzburg_env` farbox averages `~0.08`). The probe
/// therefore only supplies the hue (mildly desaturated) and a relative brightness (square-root
/// response, floored at [`WATER_SKY_REFLECT_MIN_BRIGHTNESS`]); the level is the classic
/// reflection's luminance.
#[must_use]
fn water_sky_reflect_albedo(probe: Vec3) -> Vec3 {
    let lum_w = Vec3::new(0.2126, 0.7152, 0.0722);
    let probe = probe.max(Vec3::ZERO);
    let lum = probe.dot(lum_w);
    let classic_lum = CLASSIC_WATER_SKY_REFLECT.dot(lum_w);
    let hue = if lum > 1e-4 {
        Vec3::ONE.lerp(probe / lum, 0.75)
    } else {
        CLASSIC_WATER_SKY_REFLECT / classic_lum
    };
    let brightness = (lum / WATER_SKY_REFLECT_DAYLIGHT_LUM)
        .sqrt()
        .clamp(WATER_SKY_REFLECT_MIN_BRIGHTNESS, 1.0);
    (hue * classic_lum * brightness).clamp(Vec3::ZERO, Vec3::ONE)
}

/// Vertical tolerance (Quake units) of the weather exposure test: a surface within this distance
/// below its column's highest solid surface counts as that (exposed) top surface.
#[cfg(test)]
pub const WEATHER_EXPOSURE_MARGIN: f32 = 12.0;

/// CPU reference of the `SkyCeilingMap` texture lookup in `q3_enhanced.wgsl`: the
/// clamped UV of Bevy world `(x, z)` for `bounds = (origin_x, origin_z, 1/width, 1/depth)`.
#[cfg(test)]
#[must_use]
pub fn sky_ceiling_uv(bounds: Vec4, x: f32, z: f32) -> Vec2 {
    Vec2::new((x - bounds.x) * bounds.z, (z - bounds.y) * bounds.w).clamp(Vec2::ZERO, Vec2::ONE)
}

/// CPU reference of the weather outdoor / indoor test in `q3_enhanced.wgsl`: a surface at Bevy
/// height `surface_y` under a ceiling texel `(ceiling_y, valid)` is exposed to rain / snow when
/// its column has no known shelter (`valid < 0.5`) or it is the column's top surface (within
/// [`WEATHER_EXPOSURE_MARGIN`]); anything further below a roof stays dry.
#[cfg(test)]
#[must_use]
pub fn weather_surface_exposed(ceiling_y: f32, valid: f32, surface_y: f32) -> bool {
    valid < 0.5 || surface_y >= ceiling_y - WEATHER_EXPOSURE_MARGIN
}

/// Synchronizes active Visual Lab shader flags, uniforms, and shared textures (`SkyCeilingMap`,
/// sky reflection tint, sun direction, water fog, POM/micro-detail parameters) across all
/// [`Q3EnhancedMaterial`] assets whenever Visual Lab settings, map lighting, weather, or
/// underwater state change.
///
/// Only materials whose Visual Lab values actually differ are mutably borrowed (no blanket
/// re-upload), the pass is skipped entirely while nothing changed, and while Visual Lab is
/// effectively off it does nothing at all except one restore pass after it was switched off
/// (clearing its [`VISUAL_LAB_SYNC_EXP_FLAGS`] and undoing the IBL metallic boost).
#[allow(clippy::too_many_arguments)]
pub fn sync_visual_lab_materials_system(
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    cached_eff: Option<Res<CachedEffectiveVisualLab>>,
    fog_state: Res<GlobalFogState>,
    weather: Option<Res<WeatherConfig>>,
    mut runtime: ResMut<VisualLabRuntimeAssets>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<Q3EnhancedMaterial>>,
    bone_atlas: Option<ResMut<MdmBonePaletteAtlas>>,
    mut material_events: MessageReader<AssetEvent<Q3EnhancedMaterial>>,
    (map_vfs, mut texture_cache): (Option<Res<MapVfsResource>>, Option<ResMut<TextureCache>>),
    mut state: Local<VisualLabMaterialSyncState>,
    mut added_ids: Local<Vec<AssetId<Q3EnhancedMaterial>>>,
) {
    let eff =
        CachedEffectiveVisualLab::resolve(cached_eff.as_deref(), &config, &settings, &loaded_map);
    added_ids.clear();
    for ev in material_events.read() {
        if let AssetEvent::Added { id } = ev {
            added_ids.push(*id);
        }
    }
    if !eff.active && !state.applied {
        // Visual Lab off and nothing of ours left on any material: O(1) early-out without touching
        // `Assets<Q3EnhancedMaterial>` or `materials.len()`.
        return;
    }
    // POM switched on mid-map: height maps of eligible materials are generated lazily
    // (a few per frame), then the pass below sets their POM bit.
    let mut pom_heights_added = false;
    if eff.pom
        && let (Some(vfs), Some(cache)) = (map_vfs.as_deref(), texture_cache.as_deref_mut())
        && cache.pending_pom_heights() > 0
    {
        pom_heights_added = cache.generate_pending_pom_heights(
            &vfs.vfs,
            &mut images,
            &mut materials,
            POM_LAZY_HEIGHTS_PER_FRAME,
        ) > 0;
    }
    let w_kind = weather.as_ref().map_or(WeatherKind::None, |w| w.kind);
    let weather_intensity_tenths = weather.as_ref().map_or(10u32, |w| {
        (w.intensity.clamp(0.0, 2.0) * 10.0).round() as u32
    });
    let w_intensity = weather_intensity_tenths as f32 * 0.1;
    // Only sway-eligible foliage / banner materials carry the (coarsely stepped) sway
    // vector in `exp_wind.xz`, read by the `q3_foliage_sway.wgsl` vertex stage.
    let foliage_sway = if eff.foliage {
        foliage_sway_vector(
            weather
                .as_ref()
                .map_or(WeatherConfig::default().wind, |w| w.wind),
        )
    } else {
        Vec2::ZERO
    };
    // Water depth / underwater FX follow `r_waterQuality`: Classic water (`0`) gets neither.
    let water_fx = settings.water_quality() > 0.05;
    let (water_fog_rgb, water_fog_density) = fog_state
        .water
        .map(crate::render::fog::sanitize_underwater_fog)
        .map(|wf| {
            let lin = Color::srgb(wf.color.x, wf.color.y, wf.color.z).to_linear();
            let dens = match wf.mode {
                crate::render::fog::FogMode::Linear { end, .. } => {
                    (1.0 / end.max(64.0)).clamp(0.002, 0.018)
                }
                crate::render::fog::FogMode::Exponential { density } => density.clamp(0.002, 0.018),
            };
            (Vec3::new(lin.red, lin.green, lin.blue), dens)
        })
        .unwrap_or((Vec3::new(0.06, 0.14, 0.18), 0.0));
    let water_fog_vec = Vec4::new(
        water_fog_rgb.x,
        water_fog_rgb.y,
        water_fog_rgb.z,
        water_fog_density,
    );

    let map_fog_ext = fog_state
        .effective()
        .map_or(0.0, |f| f.extinction_coefficient());
    let is_egw = loaded_map.egw.is_some();

    // Diff only material-relevant inputs instead of blanket `runtime.is_changed()` /
    // `fog_state.is_changed()` / `settings.is_changed()` so live diagnostic counters on
    // `VisualLabRuntimeAssets` (alpha shadow counts, local volumetric counts, cookie counts) never
    // trigger an O(N_materials) rescan as the player crosses PVS boundaries.
    let key = VisualLabMaterialSyncKey {
        eff,
        preset: settings.preset,
        water_fx,
        weather_kind: w_kind,
        weather_intensity_tenths,
        foliage_sway_bits: [foliage_sway.x.to_bits(), foliage_sway.y.to_bits()],
        underwater: fog_state.underwater,
        water_fog_bits: vec4_bits(water_fog_vec),
        ceiling_valid: runtime.ceiling_valid,
        ceiling_image: runtime.ceiling_texture.as_ref().map(Handle::id),
        ceiling_bounds_bits: vec4_bits(runtime.ceiling_bounds),
        sky_reflect_tint_bits: vec3_bits(runtime.sky_reflect_tint),
        interior_probe_radiance_bits: vec3_bits(runtime.interior_probe_radiance),
        has_sun: runtime.has_sun,
        sun_intensity_bits: runtime.sun_intensity.to_bits(),
        sun_dir_bevy_bits: vec3_bits(runtime.sun_dir_bevy),
        map_fog_ext_bits: map_fog_ext.to_bits(),
        is_egw,
    };
    let full_rescan = state.key != Some(key) || pom_heights_added;
    if !full_rescan && added_ids.is_empty() {
        return;
    }
    state.key = Some(key);

    if !eff.active {
        if !state.applied {
            // Visual Lab off and nothing of ours left on any material: new materials are built
            // Visual-Lab-free, so there is nothing to do.
            return;
        }
        restore_visual_lab_materials(&mut materials, &mut state.boosted_metallic);
        if let Some(mut atlas) = bone_atlas {
            atlas.set_scene_lighting(Vec4::ZERO, Vec3::ZERO, false);
        }
        state.applied = false;
        return;
    }
    state.applied = true;

    let neutral = match runtime.neutral_fallback.clone() {
        Some(h) => h,
        None => ensure_neutral_fallback_image(&mut runtime, &mut images),
    };
    let ceiling_tex = runtime
        .ceiling_texture
        .clone()
        .unwrap_or_else(|| neutral.clone());

    let reflect = water_sky_reflect_albedo(runtime.sky_reflect_tint);
    let sky_tint = Vec4::new(
        reflect.x,
        reflect.y,
        reflect.z,
        if fog_state.underwater { 1.0 } else { 0.0 },
    );
    let sun_dir = Vec4::new(
        runtime.sun_dir_bevy.x,
        runtime.sun_dir_bevy.y,
        runtime.sun_dir_bevy.z,
        if runtime.has_sun { 1.0 } else { 0.0 },
    );
    // `q3_enhanced.wgsl` only consumes `exp_wind.w` (water fog density); keep `.xyz` constant so
    // per-frame wind gusts never force full-map material uniform re-uploads.
    let wind_vec = Vec4::new(
        0.0,
        0.0,
        0.0,
        if water_fog_density > 0.0 {
            water_fog_density * 1.4
        } else {
            0.014
        },
    );
    let params_vec = Vec4::new(
        eff.micro_detail_strength,
        if eff.pom { 0.022 } else { 0.0 },
        w_intensity,
        eff.ibl_intensity,
    );
    let interior_probe = runtime.interior_probe_radiance.max(Vec3::ZERO);
    let interior_probe_vec = Vec4::new(
        interior_probe.x,
        interior_probe.y,
        interior_probe.z,
        if runtime.ceiling_valid { 1.0 } else { 0.0 },
    );

    let weather_flag = if eff.weather_surfaces && runtime.ceiling_valid {
        match w_kind {
            WeatherKind::Rain => Q3_EXP_WEATHER_RAIN,
            WeatherKind::Snow => Q3_EXP_WEATHER_SNOW,
            WeatherKind::None => 0,
        }
    } else {
        0
    };
    // Scale hybrid sun & aerial perspective automatically by map sun strength and existing map fog
    // so stormy night / dense-fog maps (Radar, Battery) keep authentic mood without double-fogging
    // or over-darkening, while sunny/snowy maps (Fuel Dump, Oasis, Rail Gun) get full Crisp Alpine.
    // Large `.egw` worlds have no baked lightmaps and already apply uniform `DistanceFog` aerial
    // haze to terrain and props alike, so skip both bits there to prevent double-hazing props
    // against the terrain.
    let sun_base_lux = if runtime.has_sun {
        sun_base_illuminance_from_intensity(runtime.sun_intensity)
    } else {
        0.0
    };
    let sun_ratio = ((sun_base_lux - 300.0) / 1100.0).clamp(0.0, 1.0);
    let low_sun = low_sun_hybrid_scale(runtime.sun_dir_bevy.y);
    let hybrid_sun_eff = if is_egw {
        0.0
    } else {
        (eff.hybrid_sun * sun_ratio * low_sun).clamp(0.0, 1.0)
    };
    let fog_clear_factor = (1.0 - map_fog_ext / 0.0018).clamp(0.35, 1.0);
    let aerial_eff = if is_egw {
        0.0
    } else {
        (eff.aerial_perspective * fog_clear_factor * sun_ratio).clamp(0.0, 1.0)
    };
    // GPU-skinned bodies share the same haze as their Q3 heads and the surrounding map.
    let aerial_enabled = aerial_eff > 0.005;
    let filter_characters = eff.dir_lightgrid && !is_egw;
    if let Some(mut atlas) = bone_atlas {
        let (sky, sun) = if aerial_enabled {
            (reflect.extend(aerial_eff), sun_dir.truncate())
        } else {
            (Vec4::ZERO, Vec3::ZERO)
        };
        atlas.set_scene_lighting(sky, sun, filter_characters);
    }

    let bind_ceiling =
        runtime.ceiling_valid && (weather_flag != 0 || eff.ibl || hybrid_sun_eff > 0.005);
    let realism_scalars = Vec3::new(eff.lightmap_ao.clamp(0.0, 1.0), hybrid_sun_eff, aerial_eff);

    let boosted = &mut state.boosted_metallic;
    if full_rescan {
        boosted.retain(|id, _| materials.contains(*id));
    }
    let mut updates: Vec<(AssetId<Q3EnhancedMaterial>, VisualLabMaterialTarget)> = Vec::new();
    let mut process_material = |id: AssetId<Q3EnhancedMaterial>, mat: &Q3EnhancedMaterial| {
        let meta = mat.extension.params.exp_info.z;
        let base_flags = mat.extension.params.flags;
        // Bits outside VISUAL_LAB_SYNC_EXP_FLAGS (Q3_EXP_DIR_LIGHTGRID) belong to the lightgrid /
        // viewmodel systems and are always preserved.
        let mut exp_flags = mat.extension.params.exp_info.x & !VISUAL_LAB_SYNC_EXP_FLAGS;
        if eff.ibl {
            exp_flags |= Q3_EXP_IBL;
        }
        if eff.micro_detail && (meta & Q3_META_ALLOW_MICRO_DETAIL) != 0 {
            exp_flags |= Q3_EXP_MICRO_DETAIL;
        }
        // A real height map only: POM over the neutral 1x1 fallback is a uniform view-dependent
        // UV shift (swimming texture).
        if eff.pom
            && (meta & Q3_META_ALLOW_POM) != 0
            && mat
                .extension
                .height_texture
                .as_ref()
                .is_some_and(|h| *h != neutral)
        {
            exp_flags |= Q3_EXP_POM;
        }
        // Apply rain/snow surface effects only to opaque/cutout world surfaces and water — never
        // to additive/alpha-blended or `polygonOffset` decals (e.g. Radar puddle splash quads).
        let allow_weather = (base_flags & Q3_FLAG_IS_WATER) != 0
            || ((base_flags & Q3_FLAG_POLYGON_OFFSET) == 0
                && matches!(mat.base.alpha_mode, AlphaMode::Opaque | AlphaMode::Mask(_)));
        if allow_weather {
            exp_flags |= weather_flag;
        }
        if eff.foliage && (meta & Q3_META_ALLOW_FOLIAGE_BACKLIGHT) != 0 {
            exp_flags |= Q3_EXP_FOLIAGE_BACKLIGHT;
        }
        let mut wind_vec = wind_vec;
        if eff.foliage && (meta & Q3_META_ALLOW_FOLIAGE_SWAY) != 0 {
            exp_flags |= Q3_EXP_FOLIAGE_SWAY;
            wind_vec.x = foliage_sway.x;
            wind_vec.z = foliage_sway.y;
        }
        if eff.water_depth && water_fx && (base_flags & Q3_FLAG_IS_WATER) != 0 {
            exp_flags |= Q3_EXP_WATER_DEPTH;
        }
        if eff.ssr && water_fx && (base_flags & Q3_FLAG_IS_WATER) != 0 {
            exp_flags |= Q3_EXP_WATER_SSR;
        }
        if eff.water_waves && water_fx && (base_flags & Q3_FLAG_IS_WATER) != 0 {
            exp_flags |= Q3_EXP_WATER_WAVES;
        }
        if eff.underwater_fx && water_fx {
            exp_flags |= Q3_EXP_UNDERWATER_CAUSTICS;
        }
        if eff.lightmap_ao > 0.001 {
            exp_flags |= Q3_EXP_LIGHTMAP_AO;
        }
        if hybrid_sun_eff > 0.005 && runtime.has_sun {
            exp_flags |= Q3_EXP_HYBRID_SUN;
        }
        if eff.material_realism {
            exp_flags |= Q3_EXP_MATERIAL_REALISM;
        }
        if filter_characters && (meta & Q3_META_CHARACTER) != 0 {
            exp_flags |= Q3_EXP_CHARACTER_LIGHTING;
        }
        if aerial_enabled {
            exp_flags |= Q3_EXP_AERIAL_PERSPECTIVE;
        }

        // Preserve full authored/hinted PBR metalness on `EtGold` materials without
        // reducing already-full values or exceeding `1.0`. Legacy pre-attenuated inputs
        // (`metallic < target_m`) still boost cleanly when IBL turns on and restore when off.
        let mut metallic = mat.base.metallic.clamp(0.0, 1.0);
        if (meta & Q3_META_BAKED_METAL) != 0 {
            if eff.ibl {
                let has_mr_tex = mat.base.metallic_roughness_texture.is_some();
                let base_m = if has_mr_tex {
                    1.0
                } else {
                    mat.extension.params.exp_lg_directed.w.clamp(0.0, 1.0)
                };
                let target_m = (base_m * 0.85).clamp(0.0, 1.0);
                if metallic < target_m - 1e-4 {
                    boosted.entry(id).or_insert(metallic);
                    metallic = target_m;
                } else if boosted.contains_key(&id) {
                    metallic = target_m;
                }
            } else if let Some(original) = boosted.remove(&id) {
                metallic = original;
            }
        }

        let ceiling_texture = if bind_ceiling {
            Some(ceiling_tex.clone())
        } else {
            mat.extension
                .ceiling_texture
                .clone()
                .or_else(|| Some(neutral.clone()))
        };
        let target = VisualLabMaterialTarget {
            exp_flags,
            metallic,
            exp_params: params_vec,
            exp_sky_tint: sky_tint,
            exp_sun_dir: sun_dir,
            exp_wind: wind_vec,
            exp_water_fog: water_fog_vec,
            exp_ceiling_bounds: runtime.ceiling_bounds,
            exp_interior_probe: interior_probe_vec,
            realism_scalars,
            ceiling_texture,
        };
        if target != VisualLabMaterialTarget::current(mat) {
            updates.push((id, target));
        }
    };
    if full_rescan {
        for (id, mat) in materials.iter() {
            process_material(id, mat);
        }
    } else {
        for id in added_ids.drain(..) {
            if let Some(mat) = materials.get(id) {
                process_material(id, mat);
            }
        }
    }
    for (id, target) in updates {
        if let Some(mut mat) = materials.get_mut(id) {
            target.write(&mut mat);
        }
    }
}

/// Clears every [`VISUAL_LAB_SYNC_EXP_FLAGS`] bit and undoes the IBL metallic boost after Visual
/// Lab was switched off (Classic preset, `r_expEnabled 0`, per-map opt-out). Uniforms and the
/// neutral fallback textures stay: the shader only reads them behind the cleared bits.
fn restore_visual_lab_materials(
    materials: &mut Assets<Q3EnhancedMaterial>,
    boosted: &mut std::collections::HashMap<AssetId<Q3EnhancedMaterial>, f32>,
) {
    let stale: Vec<AssetId<Q3EnhancedMaterial>> = materials
        .iter()
        .filter(|(id, mat)| {
            mat.extension.params.exp_info.x & VISUAL_LAB_SYNC_EXP_FLAGS != 0
                || boosted.contains_key(id)
        })
        .map(|(id, _)| id)
        .collect();
    for id in stale {
        if let Some(mut mat) = materials.get_mut(id) {
            mat.extension.params.exp_info.x &= !VISUAL_LAB_SYNC_EXP_FLAGS;
            if let Some(original) = boosted.remove(&id) {
                mat.base.metallic = original;
            }
        }
    }
    boosted.clear();
}
