//! Live application of [`RenderSettings`] to cameras, the map sun and static point lights.

use std::collections::HashMap;

use bevy::anti_alias::fxaa::Fxaa;
use bevy::camera::Hdr;
use bevy::core_pipeline::prepass::{DepthPrepass, NormalPrepass};
use bevy::core_pipeline::tonemapping::{DebandDither, Tonemapping};
use bevy::light::{CascadeShadowConfig, CascadeShadowConfigBuilder, DirectionalLightShadowMap};
use bevy::pbr::{
    ScreenSpaceAmbientOcclusion, ScreenSpaceAmbientOcclusionQualityLevel, ScreenSpaceTransmission,
    ScreenSpaceTransmissionQuality,
};
use bevy::post_process::bloom::{Bloom, BloomCompositeMode, BloomPrefilter};
use bevy::prelude::*;

use super::{PresetProfile, RenderSettings, VisualPreset};
use crate::hardware_profile::HardwareProfileState;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::image_quality::{BrightnessSettings, RenderCvarState};
use crate::render::lighting::{MapPointLight, MapSunLight, low_sun_hybrid_scale};
use crate::render::night::{self, NightLighting};
use crate::render::sky::SkyPortalCamera;
use crate::render::visual_lab::camera::early_z_depth_prepass_enabled_for_backend;
use crate::render::visual_lab::mood::{
    apply_mood_to_sun_color, compose_color_grading, compose_etgold_hdr_color_grading, mood_params,
};
use crate::render::visual_lab::{VisualLabConfig, VisualLabMoodPreset, VisualLabTonemap};

/// Far bound (Quake units) of the first sun CSM cascade. Kept identical for stock maps and the
/// longer 4-cascade `.egw` setups so close-up shadow texel density never drops (#183): with
/// Bevy's geometric split, Ultra's second cascade only grows from ~1086 to ~1148 units.
const SUN_FIRST_CASCADE_FAR_BOUND: f32 = 384.0;

/// Near bound (Quake units) of the first sun CSM cascade.
const SUN_CASCADE_MIN_DISTANCE: f32 = 4.0;

/// Residual omnidirectional `GlobalAmbientLight::brightness` (cd/m^2) on non-lightmapped `.egw`
/// worlds when HDR Sky IBL (`EnvironmentMapLight`) already supplies directional sky-vs-ground
/// diffuse irradiance and specular reflections. Keeping this as a low interior floor (~0.02–0.03
/// linear) avoids double-counting outdoor ambient and prevents Bevy's `pbr_ambient` specular term
/// (which ignores `specular_occlusion`) from washing out indoor metals and matte props at grazing
/// angles.
pub(crate) const EGW_IBL_AMBIENT_BRIGHTNESS: f32 = 75.0;

/// Fallback `GlobalAmbientLight::brightness` (cd/m^2) on non-lightmapped `.egw` worlds when Sky
/// IBL is off (`Classic` preset or `r_expIbl 0`): provides grounded shadow fill (~0.12–0.15
/// linear) instead of stock BSP's `940.0` dynamic-entity fallback.
pub(crate) const EGW_FLAT_AMBIENT_BRIGHTNESS: f32 = 240.0;

/// Map sun [`CascadeShadowConfig`] for `profile` (cascade count and far bound), tuned for
/// Quake-unit world scale. Cascades blend over [`CascadeShadowConfig::overlap_proportion`]; Bevy
/// 0.20 has no fade-out past the last cascade, so the far bound stays a hard edge.
#[must_use]
pub fn sun_cascade_config(profile: &PresetProfile) -> CascadeShadowConfig {
    // Never violate Bevy's builder asserts (`minimum < first < maximum`) on odd profiles.
    let far = profile.shadow_max_distance;
    let maximum_distance = if far.is_finite() {
        far.max(SUN_FIRST_CASCADE_FAR_BOUND * 2.0)
    } else {
        super::ULTRA_SHADOW_MAX_DISTANCE
    };
    CascadeShadowConfigBuilder {
        num_cascades: profile.cascade_count.clamp(1, 4),
        minimum_distance: SUN_CASCADE_MIN_DISTANCE,
        first_cascade_far_bound: SUN_FIRST_CASCADE_FAR_BOUND,
        maximum_distance,
        overlap_proportion: 0.2,
    }
    .build()
}

/// Whether `current` differs from `wanted` by more than a unit anywhere (cascade count, bounds).
fn cascade_config_differs(current: &CascadeShadowConfig, wanted: &CascadeShadowConfig) -> bool {
    current.bounds.len() != wanted.bounds.len()
        || current
            .bounds
            .iter()
            .zip(&wanted.bounds)
            .any(|(a, b)| (a - b).abs() > 1.0)
}

/// Scale mapping user-facing `r_bloomIntensity` (default `0.18`) to Bevy's additive [`Bloom`]
/// intensity (`~0.10` at default) so only true >1.0 HDR highlights gently bloom without creating
/// wide glare clouds around sconces and doorway lamps.
const BLOOM_INTENSITY_SCALE: f32 = 0.55;

/// Linear HDR prefilter threshold for [`make_bloom`]; paired with [`BLOOM_PREFILTER_SOFTNESS`]
/// (`knee = 0.25`) so pixels at or below `1.0` linear never leak into bloom.
const BLOOM_PREFILTER_THRESHOLD: f32 = 1.25;

/// Soft-knee fraction for [`BloomPrefilter::threshold_softness`] (`threshold - knee = 1.0`).
const BLOOM_PREFILTER_SOFTNESS: f32 = 0.20;

/// Construct a calibrated [`Bloom`] component for the given user-facing `intensity`
/// (`r_bloomIntensity`, default `0.18` -> `~0.10` effective additive bloom).
#[must_use]
pub fn make_bloom(intensity: f32) -> Bloom {
    let effective = if intensity.is_finite() {
        (intensity.clamp(0.0, 1.0) * BLOOM_INTENSITY_SCALE).clamp(0.0, 1.0)
    } else {
        0.0
    };
    Bloom {
        intensity: effective,
        low_frequency_boost: 0.28,
        low_frequency_boost_curvature: 0.80,
        high_pass_frequency: 1.0,
        prefilter: BloomPrefilter {
            threshold: BLOOM_PREFILTER_THRESHOLD,
            threshold_softness: BLOOM_PREFILTER_SOFTNESS,
        },
        // Additive compositing is required when `prefilter.threshold > 0` so non-blooming
        // pixels are never dimmed by `(1 - intensity)`.
        composite_mode: BloomCompositeMode::Additive,
        ..Bloom::NATURAL
    }
}

/// Apply a [`PresetProfile`] directly to a camera entity via [`EntityCommands`].
pub fn apply_preset_to_camera(entity_commands: &mut EntityCommands<'_>, profile: &PresetProfile) {
    apply_preset_to_camera_with_depth(entity_commands, profile, false);
}

/// Applies [`PresetProfile`] camera components with an optional ET Gold early-Z [`DepthPrepass`]
/// override (#101) so `apply_render_settings_system` never removes a prepass that
/// `apply_visual_lab_camera_system` would immediately re-insert.
fn apply_preset_to_camera_with_depth(
    entity_commands: &mut EntityCommands<'_>,
    profile: &PresetProfile,
    early_z_depth_prepass: bool,
) {
    entity_commands.insert((profile.tonemapping, profile.deband_dither, profile.msaa));

    if profile.hdr_enabled {
        entity_commands.insert(Hdr);
    } else {
        entity_commands.remove::<Hdr>();
    }

    if let Some(intensity) = profile.bloom_intensity {
        entity_commands.insert(make_bloom(intensity));
    } else {
        entity_commands.remove::<Bloom>();
    }

    if let Some(quality_level) = profile.ssao_quality {
        entity_commands.insert(ScreenSpaceAmbientOcclusion {
            quality_level,
            // Tuned for Quake-unit world scale (~36 units = 1m).
            radius: 24.0,
            constant_object_thickness: 8.0,
        });
    } else {
        // Bevy's `ScreenSpaceAmbientOcclusion` auto-inserts `NormalPrepass` via `#[require]`;
        // remove both so disabling SSAO or switching to Classic never leaks a full-scene
        // normal-mapped geometry prepass.
        entity_commands.remove::<(ScreenSpaceAmbientOcclusion, NormalPrepass)>();
    }

    if profile.fxaa_enabled {
        entity_commands.insert(Fxaa::default());
    } else {
        entity_commands.remove::<Fxaa>();
    }

    // Screen-space opaque scene copy for refractive / reflective water (`r_waterQuality >= 1`).
    // `steps: 1` performs a single copy before the `Transmissive3d` water pass (zero cost when
    // no water is visible or in Classic / `r_waterQuality 0`).
    if profile.water_quality > 0.05 {
        entity_commands.insert(ScreenSpaceTransmission {
            steps: 1,
            quality: ScreenSpaceTransmissionQuality::Low,
        });
    } else {
        entity_commands.remove::<ScreenSpaceTransmission>();
    }

    // `r_waterQuality 2` (Ultra / High water) enables `DepthPrepass` for exact water depth,
    // foreground-safe refraction, above-water caustics, shoreline foam, and water SSR. Under
    // `VisualPreset::EtGold` on Mid+ GPUs or interior-heavy BSP maps (#101),
    // `early_z_depth_prepass` keeps `DepthPrepass` active on dry maps so hardware early-Z rejects
    // occluded walls.
    if profile.water_quality >= 0.9 || early_z_depth_prepass {
        entity_commands.insert(DepthPrepass);
    } else if profile.ssao_quality.is_none() {
        entity_commands.remove::<DepthPrepass>();
    }
}

/// The camera-facing subset of a [`PresetProfile`]: the exact inputs of
/// [`apply_preset_to_camera_with_depth`]. Cached by
/// [`apply_render_settings_system`] so unrelated `RenderSettings` / `RenderCvarState` writes
/// (`r_fastsky`, `r_flares`, a preset switch's follow-up cvar mirror, ...) never re-insert or
/// remove camera components.
#[derive(Debug, Clone, Copy, PartialEq)]
struct CameraPresetKey {
    hdr_enabled: bool,
    bloom_intensity: Option<f32>,
    tonemapping: Tonemapping,
    deband_dither: DebandDither,
    ssao_quality: Option<ScreenSpaceAmbientOcclusionQualityLevel>,
    msaa: Msaa,
    fxaa_enabled: bool,
    water_transmission: bool,
    depth_prepass: bool,
}

impl CameraPresetKey {
    /// Camera-facing fields of `profile` plus the ET Gold early-Z prepass decision.
    #[must_use]
    pub const fn from_profile(profile: &PresetProfile, early_z_depth_prepass: bool) -> Self {
        Self {
            hdr_enabled: profile.hdr_enabled,
            bloom_intensity: profile.bloom_intensity,
            tonemapping: profile.tonemapping,
            deband_dither: profile.deband_dither,
            ssao_quality: profile.ssao_quality,
            msaa: profile.msaa,
            fxaa_enabled: profile.fxaa_enabled,
            water_transmission: profile.water_quality > 0.05,
            depth_prepass: profile.water_quality >= 0.9 || early_z_depth_prepass,
        }
    }
}

/// What [`apply_render_settings_system`] last applied to every camera and map sun light.
#[derive(Debug, Default)]
pub struct AppliedRenderSettings {
    camera: Option<CameraPresetKey>,
    brightness: Option<BrightnessSettings>,
    mood: Option<VisualLabMoodPreset>,
    tonemap: VisualLabTonemap,
    lightmap_ao_bits: u32,
    hybrid_sun_bits: u32,
    contrast_delta_bits: u32,
    saturation_delta_bits: u32,
    night_factor_bits: u32,
    night_amount_bits: u32,
    sun_base_colors: HashMap<Entity, Color>,
    /// Whether the last applied profile was resolved for a large `.egw` world.
    large_world: Option<bool>,
    /// Whether Sky IBL was active on the last pass (drives `.egw` `GlobalAmbientLight` floor).
    ibl: Option<bool>,
}

/// Live-apply system synchronizing [`RenderSettings`] changes to cameras, shadows,
/// ambient lighting, and atmospheric point lights without restarting.
///
/// Every write is diffed: camera components are only re-inserted when their
/// [`CameraPresetKey`] changes (or a camera is new), a brightness- or mood-only change only swaps
/// the [`ColorGrading`](bevy::render::view::ColorGrading) (and subtle sun tint/illuminance for
/// mood, never altering sun direction), and light / shadow fields are written only when they
/// differ.
#[allow(clippy::too_many_arguments)]
pub fn apply_render_settings_system(
    mut commands: Commands,
    settings: Res<RenderSettings>,
    cvars: Option<Res<RenderCvarState>>,
    visual_lab: Option<Res<VisualLabConfig>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
    hw_profile: Option<Res<HardwareProfileState>>,
    mut ambient: ResMut<GlobalAmbientLight>,
    mut shadow_map: ResMut<DirectionalLightShadowMap>,
    cameras: Query<
        (Entity, Ref<Camera3d>),
        (
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut sun_lights: Query<(
        Entity,
        &mut DirectionalLight,
        Ref<MapSunLight>,
        Option<&mut CascadeShadowConfig>,
        Option<&Transform>,
    )>,
    mut point_lights: Query<(&MapPointLight, &mut Visibility)>,
    night: Option<Res<NightLighting>>,
    mut applied: Local<AppliedRenderSettings>,
) {
    // Large ETGold Worlds stretch sun shadows much farther than stock BSP maps (#183).
    let large_world = loaded_map.as_deref().is_some_and(|m| m.egw.is_some());
    let mut profile = settings.profile_for_world(large_world);
    let settings_changed = settings.is_changed();
    let brightness_changed = cvars.as_ref().is_some_and(|c| c.is_changed());
    let mood_inputs_changed = visual_lab.as_ref().is_some_and(|v| v.is_changed())
        || loaded_map.as_ref().is_some_and(|m| m.is_changed());
    let hw_changed = hw_profile.as_ref().is_some_and(|hp| hp.is_changed());
    let night_changed = night.as_ref().is_some_and(|n| n.is_changed());
    let night_amount = night
        .as_deref()
        .map_or(0.0, NightLighting::effective_amount);
    let has_new_camera = cameras.iter().any(|(_, cam)| cam.is_added());
    let has_new_sun = sun_lights.iter().any(|(entity, _, meta, _, _)| {
        meta.is_changed() || !applied.sun_base_colors.contains_key(&entity)
    });
    let large_world_dirty = applied.large_world != Some(large_world);
    if !settings_changed
        && !large_world_dirty
        && !has_new_camera
        && !brightness_changed
        && !mood_inputs_changed
        && !hw_changed
        && !has_new_sun
        && !night_changed
    {
        return;
    }

    let brightness = cvars
        .as_ref()
        .map_or_else(BrightnessSettings::default, |c| c.brightness);
    let map_name = loaded_map.as_deref().and_then(|m| m.map_name.as_deref());
    let eff_vl = visual_lab.as_deref().map_or_else(Default::default, |cfg| {
        cfg.effective(settings.preset, map_name)
    });
    let mood = eff_vl.mood_preset;
    if profile.hdr_enabled {
        match eff_vl.tonemap {
            VisualLabTonemap::Inherit => {}
            VisualLabTonemap::TonyMcMapface => profile.tonemapping = Tonemapping::TonyMcMapface,
            VisualLabTonemap::AgX => profile.tonemapping = Tonemapping::AgX,
            VisualLabTonemap::AcesFitted => profile.tonemapping = Tonemapping::AcesFitted,
            VisualLabTonemap::BlenderFilmic => profile.tonemapping = Tonemapping::BlenderFilmic,
        }
    }
    // Night lighting (`r_expNightLighting`): a night-only, high-threshold HDR bloom so boosted lamp
    // cores and lit windows glow while dark plaster (< 1.0 linear) never blooms.
    if night_amount > 0.0 && profile.hdr_enabled && settings.preset == VisualPreset::EtGold {
        let night_bloom = night::NIGHT_BLOOM_INTENSITY * night_amount;
        profile.bloom_intensity = Some(
            profile
                .bloom_intensity
                .map_or(night_bloom, |user| user.max(night_bloom)),
        );
    }
    let hw_tier = hw_profile.as_deref().map(|hp| hp.recommendation.tier);
    let is_metal = hw_profile
        .as_deref()
        .is_some_and(HardwareProfileState::is_metal_backend);
    let bsp_clusters = loaded_map
        .as_deref()
        .and_then(|m| m.bsp.as_deref())
        .map_or(0, |b| usize::try_from(b.vis_data.num_vecs).unwrap_or(0));
    let early_z_depth_prepass =
        early_z_depth_prepass_enabled_for_backend(settings.preset, hw_tier, bsp_clusters, is_metal);
    let camera_key = CameraPresetKey::from_profile(&profile, early_z_depth_prepass);
    let preset_dirty = applied.camera != Some(camera_key);
    let brightness_dirty = applied.brightness != Some(brightness);
    let mood_dirty = applied.mood != Some(mood);
    let tonemap_dirty = applied.tonemap != eff_vl.tonemap;
    let ao_dirty = applied.lightmap_ao_bits != eff_vl.lightmap_ao.to_bits();
    let hybrid_sun_dirty = applied.hybrid_sun_bits != eff_vl.hybrid_sun.to_bits();
    let ibl_dirty = applied.ibl != Some(eff_vl.ibl);
    // Physical night eye-adaptation factor derived from the loaded map's base sun illuminance:
    // daylight/snow maps (Fuel Dump 2156, Oasis 1954, Battery 1549) stay at 0.0; moonlit/stormy
    // night maps (Gold Rush 739 -> 0.39, Radar 233 -> 1.0) receive calibrated EV lift so dark
    // maps stay competitively readable without milky pre-tonemap gamma washout.
    let night_factor = sun_lights
        .iter()
        .next()
        .map_or(0.0_f32, |(_, _, meta, _, _)| {
            night::night_factor_from_sun_illuminance(meta.base_illuminance)
        });
    let grading_dirty = applied.contrast_delta_bits != eff_vl.contrast_delta.to_bits()
        || applied.saturation_delta_bits != eff_vl.saturation_delta.to_bits()
        || applied.night_factor_bits != night_factor.to_bits()
        || applied.night_amount_bits != night_amount.to_bits();
    applied.camera = Some(camera_key);
    applied.brightness = Some(brightness);
    applied.mood = Some(mood);
    applied.tonemap = eff_vl.tonemap;
    applied.lightmap_ao_bits = eff_vl.lightmap_ao.to_bits();
    applied.hybrid_sun_bits = eff_vl.hybrid_sun.to_bits();
    applied.contrast_delta_bits = eff_vl.contrast_delta.to_bits();
    applied.saturation_delta_bits = eff_vl.saturation_delta.to_bits();
    applied.night_factor_bits = night_factor.to_bits();
    applied.night_amount_bits = night_amount.to_bits();
    applied.large_world = Some(large_world);
    applied.ibl = Some(eff_vl.ibl);

    for (cam_entity, cam_ref) in &cameras {
        let is_new = cam_ref.is_added();
        if !is_new
            && !preset_dirty
            && !brightness_dirty
            && !mood_dirty
            && !tonemap_dirty
            && !ao_dirty
            && !grading_dirty
        {
            continue;
        }
        let mut ec = commands.entity(cam_entity);
        if is_new || preset_dirty || tonemap_dirty || ao_dirty {
            apply_preset_to_camera_with_depth(&mut ec, &profile, early_z_depth_prepass);
            if eff_vl.lightmap_ao > 0.001
                && let Some(quality_level) = profile.ssao_quality
            {
                // Architectural-scale SSAO (~1.35 m radius in Quake units) so bunker corners,
                // overhangs, steps, and snow-wall junctions receive lush grounding AO.
                ec.insert(ScreenSpaceAmbientOcclusion {
                    quality_level,
                    radius: 48.0,
                    constant_object_thickness: 18.0,
                });
            }
        }
        let mut grading = if settings.preset == VisualPreset::EtGold && profile.hdr_enabled {
            compose_etgold_hdr_color_grading(&brightness, mood, night_factor, night_amount)
        } else {
            compose_color_grading(&brightness, mood)
        };
        if eff_vl.contrast_delta.abs() > 1e-4 {
            // Non-crushing photographic S-curve via highlight gain + gentle midtone gamma
            // (unlike Bevy's linear `section.contrast`, this never pulls dark pixels below 0.0).
            let c = (1.0 + eff_vl.contrast_delta).clamp(0.8, 1.5);
            grading.highlights.gain *= c;
            grading.shadows.gamma = (grading.shadows.gamma / c.powf(0.35)).clamp(0.5, 3.0);
        }
        if eff_vl.saturation_delta.abs() > 1e-4 {
            let s = (1.0 + eff_vl.saturation_delta).clamp(0.5, 1.6);
            grading.global.post_saturation *= s;
        }
        ec.insert(grading);
    }

    if settings_changed || mood_dirty || hybrid_sun_dirty || has_new_sun || large_world_dirty {
        if has_new_sun {
            applied
                .sun_base_colors
                .retain(|entity, _| sun_lights.contains(*entity));
        }
        let mood_sun_scale = mood_params(mood).map_or(1.0, |p| p.sun_illuminance_scale);
        let cascades_dirty = settings_changed || has_new_sun || large_world_dirty;
        let wanted_cascades = cascades_dirty.then(|| sun_cascade_config(&profile));
        for (sun_entity, mut dir_light, sun_meta, cascade_cfg, sun_tf) in &mut sun_lights {
            let base_color = if sun_meta.is_changed() {
                applied.sun_base_colors.insert(sun_entity, dir_light.color);
                dir_light.color
            } else {
                *applied
                    .sun_base_colors
                    .entry(sun_entity)
                    .or_insert(dir_light.color)
            };
            // Scale hybrid real-time sun automatically by the map's sun intensity and elevation so
            // stormy night maps (Radar) keep 100% rich night lightmaps, low-angle grazing suns
            // (Battery 8°) blend softly with Q3Map2's baked penumbras (#215), and high-angle sunny
            // maps (Fuel Dump, Oasis) get full crisp 2048px CSM shadows and PBR sunlight. Large
            // `.egw` worlds have no baked BSP lightmaps — their `EgwSunLight` is already full
            // real-time direct sun, so `hybrid_lux_boost` must never stack on top of it.
            let sun_dir_y = sun_tf.map_or(0.5, |tf| -tf.forward().y);
            let low_sun = low_sun_hybrid_scale(sun_dir_y);
            let sun_ratio = ((sun_meta.base_illuminance - 300.0) / 1100.0).clamp(0.0, 1.0);
            let hybrid_eff = if large_world {
                0.0
            } else {
                eff_vl.hybrid_sun * sun_ratio * low_sun
            };
            let hybrid_on = hybrid_eff > 0.005 && profile.directional_shadows;
            let hybrid_lux_boost = if hybrid_on {
                1.0 + hybrid_eff * 2.1
            } else {
                1.0
            };
            let illuminance = sun_meta.base_illuminance
                * profile.sun_illuminance_scale
                * mood_sun_scale
                * hybrid_lux_boost;
            let color = apply_mood_to_sun_color(base_color, mood);
            // Slightly increase normal bias at grazing sun angles (< 18°) to avoid shadow acne
            // across long coastal slopes without detaching high-angle contact shadows.
            let normal_bias = 2.5 + (1.0 - low_sun) * 1.6;
            if dir_light.shadow_maps_enabled != profile.directional_shadows
                || dir_light.illuminance != illuminance
                || dir_light.color != color
                || dir_light.affects_lightmapped_mesh_diffuse != hybrid_on
                || (dir_light.shadow_normal_bias - normal_bias).abs() > 1e-3
            {
                dir_light.shadow_maps_enabled = profile.directional_shadows;
                dir_light.illuminance = illuminance;
                dir_light.color = color;
                dir_light.affects_lightmapped_mesh_diffuse = hybrid_on;
                dir_light.shadow_normal_bias = normal_bias;
            }
            if let Some(wanted) = wanted_cascades.as_ref()
                && let Some(mut cfg) = cascade_cfg
                && cascade_config_differs(&cfg, wanted)
            {
                *cfg = wanted.clone();
            }
        }
    }

    if settings_changed || large_world_dirty || ibl_dirty {
        let target_ambient = if large_world {
            if eff_vl.ibl {
                EGW_IBL_AMBIENT_BRIGHTNESS
            } else {
                EGW_FLAT_AMBIENT_BRIGHTNESS
            }
        } else {
            profile.ambient_brightness
        };
        if (ambient.brightness - target_ambient).abs() > 1e-3 || ambient.affects_lightmapped_meshes
        {
            ambient.brightness = target_ambient;
            ambient.affects_lightmapped_meshes = false;
        }
    }

    if !settings_changed {
        return;
    }

    if shadow_map.size != profile.shadow_map_size {
        shadow_map.size = profile.shadow_map_size;
    }

    for (point_meta, mut vis) in &mut point_lights {
        vis.set_if_neq(if point_meta.budget_rank < profile.max_point_lights {
            Visibility::Inherited
        } else {
            Visibility::Hidden
        });
    }

    if preset_dirty {
        tracing::info!(
            preset = settings.preset.label(),
            hdr = profile.hdr_enabled,
            shadows = profile.directional_shadows,
            shadow_size = profile.shadow_map_size,
            ssao = profile.ssao_quality.is_some(),
            water_quality = profile.water_quality,
            "applied visual preset"
        );
    }
}
