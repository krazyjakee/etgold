//! Visual Lab live material sync (`#188`, `#192`–`#196`): experimental shader flags, uniforms
//! and shared textures across every [`Q3EnhancedMaterial`].

use bevy::prelude::*;

use super::{
    EffectiveVisualLab, VisualLabConfig, VisualLabRuntimeAssets, ensure_neutral_fallback_image,
};
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::fog::GlobalFogState;
use crate::render::material::{
    Q3_EXP_FOLIAGE_BACKLIGHT, Q3_EXP_IBL, Q3_EXP_MICRO_DETAIL, Q3_EXP_POM,
    Q3_EXP_UNDERWATER_CAUSTICS, Q3_EXP_WATER_DEPTH, Q3_EXP_WEATHER_RAIN, Q3_EXP_WEATHER_SNOW,
    Q3_FLAG_IS_WATER, Q3_META_ALLOW_FOLIAGE_BACKLIGHT, Q3_META_ALLOW_MICRO_DETAIL,
    Q3_META_ALLOW_POM, Q3_META_BAKED_METAL, Q3EnhancedMaterial,
};
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::vfx::{WeatherConfig, WeatherKind};

/// Experimental shader bits owned (set and cleared) by [`sync_visual_lab_materials_system`].
///
/// `Q3_EXP_DIR_LIGHTGRID` is deliberately excluded: it is owned per material by the dynamic
/// lightgrid and first-person viewmodel systems (the viewmodel is always lightgrid-shaded, even
/// with Visual Lab off), so the material sync never sets or clears it.
pub const VISUAL_LAB_SYNC_EXP_FLAGS: u32 = Q3_EXP_IBL
    | Q3_EXP_MICRO_DETAIL
    | Q3_EXP_POM
    | Q3_EXP_WEATHER_RAIN
    | Q3_EXP_WEATHER_SNOW
    | Q3_EXP_FOLIAGE_BACKLIGHT
    | Q3_EXP_WATER_DEPTH
    | Q3_EXP_UNDERWATER_CAUSTICS;

/// State remembered by [`sync_visual_lab_materials_system`] between runs.
#[derive(Debug, Default)]
pub struct VisualLabMaterialSyncState {
    /// Inputs of the last pass (`None` before the first run).
    key: Option<VisualLabMaterialSyncKey>,
    /// Whether any material may still carry Visual Lab state (bits, metallic boost).
    applied: bool,
    /// Pre-boost `metallic` of every baked-metal material the IBL boost (`#188`) raised.
    boosted_metallic: std::collections::HashMap<AssetId<Q3EnhancedMaterial>, f32>,
}

type VisualLabMaterialSyncKey = (
    EffectiveVisualLab,
    VisualPreset,
    WeatherKind,
    bool,
    bool,
    usize,
);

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
    ceiling_texture: Option<Handle<Image>>,
    height_texture: Option<Handle<Image>>,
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
            ceiling_texture: mat.extension.ceiling_texture.clone(),
            height_texture: mat.extension.height_texture.clone(),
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
        mat.extension.ceiling_texture = self.ceiling_texture;
        mat.extension.height_texture = self.height_texture;
        mat.base.metallic = self.metallic;
    }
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
    fog_state: Res<GlobalFogState>,
    weather: Option<Res<WeatherConfig>>,
    mut runtime: ResMut<VisualLabRuntimeAssets>,
    mut images: ResMut<Assets<Image>>,
    mut materials: ResMut<Assets<Q3EnhancedMaterial>>,
    mut state: Local<VisualLabMaterialSyncState>,
) {
    let eff = config.effective(settings.preset, loaded_map.map_name.as_deref());
    let w_kind = weather.as_ref().map_or(WeatherKind::None, |w| w.kind);
    let w_intensity = weather
        .as_ref()
        .map_or(1.0, |w| w.intensity.clamp(0.0, 2.0));
    let w_wind = weather
        .as_ref()
        .map_or(Vec3::new(18.0, 0.0, 8.0), |w| w.wind);
    let mat_len = materials.len();
    let key = (
        eff,
        settings.preset,
        w_kind,
        fog_state.underwater,
        runtime.ceiling_valid,
        mat_len,
    );
    if state.key == Some(key)
        && !runtime.is_changed()
        && !fog_state.is_changed()
        && !settings.is_changed()
    {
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

    let (water_fog_rgb, water_fog_density) = fog_state
        .water
        .map(|wf| {
            let lin = Color::srgb(wf.color.x, wf.color.y, wf.color.z).to_linear();
            let dens = match wf.mode {
                crate::render::fog::FogMode::Linear { end, .. } => {
                    (1.0 / end.max(64.0)).clamp(0.002, 0.05)
                }
                crate::render::fog::FogMode::Exponential { density } => density.clamp(0.002, 0.05),
            };
            (Vec3::new(lin.red, lin.green, lin.blue), dens)
        })
        .unwrap_or((Vec3::new(0.06, 0.14, 0.18), 0.0));

    let sky_tint = Vec4::new(
        runtime.sky_reflect_tint.x,
        runtime.sky_reflect_tint.y,
        runtime.sky_reflect_tint.z,
        if fog_state.underwater { 1.0 } else { 0.0 },
    );
    let sun_dir = Vec4::new(
        runtime.sun_dir_bevy.x,
        runtime.sun_dir_bevy.y,
        runtime.sun_dir_bevy.z,
        if runtime.has_sun { 1.0 } else { 0.0 },
    );
    let wind_vec = Vec4::new(
        w_wind.x,
        w_wind.y,
        w_wind.z,
        if water_fog_density > 0.0 {
            water_fog_density * 1.4
        } else {
            0.014
        },
    );
    let water_fog_vec = Vec4::new(
        water_fog_rgb.x,
        water_fog_rgb.y,
        water_fog_rgb.z,
        water_fog_density,
    );
    let params_vec = Vec4::new(
        eff.micro_detail_strength,
        if eff.pom { 0.022 } else { 0.0 },
        w_intensity,
        eff.ibl_intensity,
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

    let boosted = &mut state.boosted_metallic;
    boosted.retain(|id, _| materials.contains(*id));
    let mut updates: Vec<(AssetId<Q3EnhancedMaterial>, VisualLabMaterialTarget)> = Vec::new();
    for (id, mat) in materials.iter() {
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
        if eff.pom && (meta & Q3_META_ALLOW_POM) != 0 && mat.extension.height_texture.is_some() {
            exp_flags |= Q3_EXP_POM;
        }
        exp_flags |= weather_flag;
        if eff.foliage && (meta & Q3_META_ALLOW_FOLIAGE_BACKLIGHT) != 0 {
            exp_flags |= Q3_EXP_FOLIAGE_BACKLIGHT;
        }
        if eff.water_depth && (base_flags & Q3_FLAG_IS_WATER) != 0 {
            exp_flags |= Q3_EXP_WATER_DEPTH;
        }
        if eff.underwater_fx {
            exp_flags |= Q3_EXP_UNDERWATER_CAUSTICS;
        }

        // #188 Unlock fuller PBR metalness on baked-lit metal props while IBL is active; the
        // pre-boost value is remembered and restored when IBL / Visual Lab goes off.
        let mut metallic = mat.base.metallic;
        if (meta & Q3_META_BAKED_METAL) != 0 {
            if eff.ibl {
                let has_mr_tex = mat.base.metallic_roughness_texture.is_some();
                let base_m = if has_mr_tex {
                    1.0
                } else {
                    mat.extension.params.exp_lg_directed.w
                };
                let target_m = base_m * 0.85;
                // A copy of an already-boosted material (lightgrid variant, remap) carries the
                // boost itself: its pre-boost value is the preset's baked-metal scalar.
                boosted
                    .entry(id)
                    .or_insert(if (metallic - target_m).abs() <= 1e-3 {
                        base_m * 0.3
                    } else {
                        metallic
                    });
                metallic = target_m;
            } else if let Some(original) = boosted.remove(&id) {
                metallic = original;
            }
        }

        let ceiling_texture = if weather_flag != 0 {
            Some(ceiling_tex.clone())
        } else {
            mat.extension
                .ceiling_texture
                .clone()
                .or_else(|| Some(neutral.clone()))
        };
        let height_texture = mat
            .extension
            .height_texture
            .clone()
            .or_else(|| Some(neutral.clone()));
        let target = VisualLabMaterialTarget {
            exp_flags,
            metallic,
            exp_params: params_vec,
            exp_sky_tint: sky_tint,
            exp_sun_dir: sun_dir,
            exp_wind: wind_vec,
            exp_water_fog: water_fog_vec,
            exp_ceiling_bounds: runtime.ceiling_bounds,
            ceiling_texture,
            height_texture,
        };
        if target != VisualLabMaterialTarget::current(mat) {
            updates.push((id, target));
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
