//! Visual Lab atmospheric timecycle / mood grading override (`#315`, `r_expMoodPreset`).
//!
//! Cohesively layers a curated mood preset (`"golden_hour"`, `"overcast"`, `"moonlit"`,
//! `"war_film"`) across Bevy's camera [`ColorGrading`], sky horizon haze tint, non-underwater
//! distance fog, and subtle directional sun illuminance / colour tint.
//!
//! Safety & compatibility invariants:
//! - `"map"` (`VisualLabMoodPreset::Map`), `r_expEnabled 0`, `VisualPreset::Classic`, and maps
//!   in `r_expDisabledMaps` are strict no-ops that restore exact baseline grading, fog, sky, and
//!   sun colour bit-for-bit.
//! - Always composes on top of [`BrightnessSettings`] (`r_gamma` / `r_intensity`) so user
//!   brightness calibration is preserved.
//! - Shadow gain and exposure offsets stay strictly within readable bounds so player silhouettes
//!   never disappear into crushed blacks.
//! - Never modifies `q3map_sun` direction so dynamic shadows always agree with baked BSP
//!   lightmaps.

use bevy::color::LinearRgba;
use bevy::prelude::*;
use bevy::render::view::ColorGrading;

use super::VisualLabMoodPreset;
use crate::render::image_quality::{BrightnessSettings, DEFAULT_GAMMA};

/// Lower safety bound on shadow gain so enemy silhouettes never crush into pure black.
pub const MIN_SAFE_SHADOWS_GAIN: f32 = 0.85;
/// Upper safety bound on shadow gain to avoid washing out dark interiors.
pub const MAX_SAFE_SHADOWS_GAIN: f32 = 1.20;
/// Lower safety bound on EV exposure offset (stops) to preserve competitive readability.
pub const MIN_SAFE_EXPOSURE_DELTA: f32 = -0.35;
/// Upper safety bound on EV exposure offset (stops) to avoid clipping sunlit maps.
pub const MAX_SAFE_EXPOSURE_DELTA: f32 = 0.25;

/// Curated atmospheric & filmic grading parameters for a non-default [`VisualLabMoodPreset`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MoodAtmosphereParams {
    /// CIE 1931 *x* chromaticity shift (positive = warmer, negative = cooler).
    pub temperature: f32,
    /// CIE 1931 *y* chromaticity shift (positive = magenta, negative = green).
    pub tint: f32,
    /// Post-tonemapping saturation multiplier (`1.0` = neutral).
    pub post_saturation: f32,
    /// Exposure delta in EV stops added to `BrightnessSettings` exposure.
    pub exposure_delta: f32,
    /// Shadow section gain multiplier (bounded by [`MIN_SAFE_SHADOWS_GAIN`]..=[`MAX_SAFE_SHADOWS_GAIN`]).
    pub shadows_gain: f32,
    /// Highlight section gain multiplier (`1.0` = neutral).
    pub highlights_gain: f32,
    /// Midtone gamma multiplier layered over user `r_gamma`.
    pub midtones_gamma_scale: f32,
    /// Linear RGB target tint for sky horizon haze blending.
    pub sky_horizon_tint: Vec3,
    /// Blend weight (`0..=1`) toward [`Self::sky_horizon_tint`].
    pub sky_horizon_mix: f32,
    /// Display-space sRGB target tint for non-underwater distance fog.
    pub fog_tint: Vec3,
    /// Blend weight (`0..=1`) toward [`Self::fog_tint`].
    pub fog_mix: f32,
    /// Linear RGB multiplier applied to the map sun's colour (direction is never altered).
    pub sun_color_tint: Vec3,
    /// Illuminance multiplier applied to the map sun (direction is never altered).
    pub sun_illuminance_scale: f32,
}

/// Returns the curated [`MoodAtmosphereParams`] for `preset`, or `None` for
/// [`VisualLabMoodPreset::Map`] (strict pass-through).
#[must_use]
pub const fn mood_params(preset: VisualLabMoodPreset) -> Option<MoodAtmosphereParams> {
    match preset {
        VisualLabMoodPreset::Map => None,
        VisualLabMoodPreset::GoldenHour => Some(MoodAtmosphereParams {
            temperature: 0.065,
            tint: 0.012,
            post_saturation: 1.08,
            exposure_delta: 0.06,
            shadows_gain: 1.02,
            highlights_gain: 1.08,
            midtones_gamma_scale: 1.02,
            sky_horizon_tint: Vec3::new(0.86, 0.44, 0.18),
            sky_horizon_mix: 0.48,
            fog_tint: Vec3::new(0.84, 0.62, 0.42),
            fog_mix: 0.42,
            sun_color_tint: Vec3::new(1.0, 0.82, 0.58),
            sun_illuminance_scale: 1.12,
        }),
        VisualLabMoodPreset::Overcast => Some(MoodAtmosphereParams {
            temperature: -0.030,
            tint: -0.008,
            post_saturation: 0.84,
            exposure_delta: -0.05,
            shadows_gain: 1.06,
            highlights_gain: 0.90,
            midtones_gamma_scale: 1.03,
            sky_horizon_tint: Vec3::new(0.36, 0.41, 0.48),
            sky_horizon_mix: 0.45,
            fog_tint: Vec3::new(0.58, 0.62, 0.67),
            fog_mix: 0.45,
            sun_color_tint: Vec3::new(0.84, 0.88, 0.95),
            sun_illuminance_scale: 0.72,
        }),
        VisualLabMoodPreset::Moonlit => Some(MoodAtmosphereParams {
            temperature: -0.075,
            tint: 0.008,
            post_saturation: 0.76,
            exposure_delta: -0.22,
            shadows_gain: 0.94,
            highlights_gain: 0.92,
            midtones_gamma_scale: 0.96,
            sky_horizon_tint: Vec3::new(0.08, 0.14, 0.28),
            sky_horizon_mix: 0.55,
            fog_tint: Vec3::new(0.24, 0.31, 0.46),
            fog_mix: 0.52,
            sun_color_tint: Vec3::new(0.68, 0.80, 1.0),
            sun_illuminance_scale: 0.62,
        }),
        VisualLabMoodPreset::WarFilm => Some(MoodAtmosphereParams {
            temperature: 0.022,
            tint: -0.018,
            post_saturation: 0.56,
            exposure_delta: -0.04,
            shadows_gain: 0.92,
            highlights_gain: 1.04,
            midtones_gamma_scale: 0.97,
            sky_horizon_tint: Vec3::new(0.34, 0.33, 0.28),
            sky_horizon_mix: 0.40,
            fog_tint: Vec3::new(0.52, 0.50, 0.44),
            fog_mix: 0.40,
            sun_color_tint: Vec3::new(0.95, 0.92, 0.82),
            sun_illuminance_scale: 0.92,
        }),
    }
}

/// Composes `mood` on top of the user's [`BrightnessSettings`] (`r_gamma` / `r_intensity`).
///
/// When `mood == VisualLabMoodPreset::Map`, returns `brightness.color_grading()` identically
/// (bit-for-bit).
#[must_use]
pub fn compose_color_grading(
    brightness: &BrightnessSettings,
    mood: VisualLabMoodPreset,
) -> ColorGrading {
    let mut grading = brightness.color_grading();
    let Some(p) = mood_params(mood) else {
        return grading;
    };

    grading.global.exposure += p
        .exposure_delta
        .clamp(MIN_SAFE_EXPOSURE_DELTA, MAX_SAFE_EXPOSURE_DELTA);
    grading.global.temperature += p.temperature;
    grading.global.tint += p.tint;
    grading.global.post_saturation *= p.post_saturation.clamp(0.35, 1.5);
    grading.shadows.gain *= p
        .shadows_gain
        .clamp(MIN_SAFE_SHADOWS_GAIN, MAX_SAFE_SHADOWS_GAIN);
    grading.highlights.gain *= p.highlights_gain.clamp(0.75, 1.35);
    grading.midtones.gamma =
        (grading.midtones.gamma * p.midtones_gamma_scale.clamp(0.80, 1.20)).clamp(0.5, 3.0);
    grading
}

/// Composes `ET Gold` HDR Crisp Alpine camera grading on top of `brightness` and `mood`:
/// normalizes stock `r_gamma = 1.3` out of pre-tonemap linear space so shadows stay deep and rich
/// instead of washing out, applies subtle daylight/night eye-adaptation exposure (`night_factor`
/// in `0..=1`), a non-crushing filmic S-curve (`highlights.gain` + `shadows.gamma`), and natural
/// post-tonemap saturation.
///
/// `night_lighting` (`0..=1`, effective `render::night::NightLighting::amount`) trims the flat
/// night exposure lift and adds a small shadow-only lift, so deep shadows stay readable while lamp
/// pools and lit windows are no longer brightened as much as the moonlit walls around them.
#[must_use]
pub fn compose_etgold_hdr_color_grading(
    brightness: &BrightnessSettings,
    mood: VisualLabMoodPreset,
    night_factor: f32,
    night_lighting: f32,
) -> ColorGrading {
    let effective_brightness = BrightnessSettings {
        gamma: (brightness.gamma / DEFAULT_GAMMA).clamp(0.5, 3.0),
        ..*brightness
    };
    let mut grading = compose_color_grading(&effective_brightness, mood);
    let nf = if night_factor.is_finite() {
        night_factor.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let nl = if night_lighting.is_finite() {
        night_lighting.clamp(0.0, 1.0)
    } else {
        0.0
    };
    grading.global.exposure += 0.22 + nf * 0.50 * (1.0 - 0.25 * nl);
    let base_c: f32 = 1.04;
    grading.highlights.gain *= base_c;
    grading.shadows.gamma = (grading.shadows.gamma / base_c.powf(0.35)).clamp(0.5, 3.0);
    if nl > 0.0 {
        // Shadow-only lift (`pow(x, 1 / gamma)` brightens the darkest levels most) restoring
        // deep-shadow readability lost with the trimmed global lift, without lifting lamp pools.
        // The moonlit midrange itself is dimmed in the night post pass (`night_lighting.wgsl`).
        grading.shadows.gamma = (grading.shadows.gamma * (1.0 + 0.06 * nl * nf)).clamp(0.5, 3.0);
    }
    grading.global.post_saturation *= 1.18;
    grading
}

/// Modulates a display-space (`0..=1` sRGB) fog colour with `mood`.
///
/// Returns `base_srgb` untouched when `mood == VisualLabMoodPreset::Map`.
#[must_use]
pub fn apply_mood_to_fog_color(base_srgb: Vec3, mood: VisualLabMoodPreset) -> Vec3 {
    let Some(p) = mood_params(mood) else {
        return base_srgb;
    };
    base_srgb
        .clamp(Vec3::ZERO, Vec3::ONE)
        .lerp(p.fog_tint, p.fog_mix.clamp(0.0, 1.0))
        .clamp(Vec3::ZERO, Vec3::ONE)
}

/// Modulates a linear RGB sky horizon haze colour with `mood`.
///
/// Returns `base_linear` untouched when `mood == VisualLabMoodPreset::Map`.
#[must_use]
pub fn apply_mood_to_sky_horizon(base_linear: Vec3, mood: VisualLabMoodPreset) -> Vec3 {
    let Some(p) = mood_params(mood) else {
        return base_linear;
    };
    base_linear
        .clamp(Vec3::ZERO, Vec3::ONE)
        .lerp(p.sky_horizon_tint, p.sky_horizon_mix.clamp(0.0, 1.0))
        .clamp(Vec3::ZERO, Vec3::ONE)
}

/// Modulates a directional sun [`Color`] with `mood` without ever altering sun direction.
///
/// Returns `base` untouched when `mood == VisualLabMoodPreset::Map`.
#[must_use]
pub fn apply_mood_to_sun_color(base: Color, mood: VisualLabMoodPreset) -> Color {
    let Some(p) = mood_params(mood) else {
        return base;
    };
    let lin = base.to_linear();
    Color::LinearRgba(LinearRgba::new(
        (lin.red * p.sun_color_tint.x).max(0.0),
        (lin.green * p.sun_color_tint.y).max(0.0),
        (lin.blue * p.sun_color_tint.z).max(0.0),
        lin.alpha,
    ))
}

#[cfg(test)]
mod tests {
    use bevy::light::DirectionalLightShadowMap;

    use super::*;
    use crate::render::bsp_loader::LoadedMapAssets;
    use crate::render::fog::{FogMode, FogSpec, GlobalFogState, sync_global_fog_system};
    use crate::render::image_quality::RenderCvarState;
    use crate::render::lighting::MapSunLight;
    use crate::render::presets::{RenderSettings, VisualPreset, apply_render_settings_system};
    use crate::render::sky::{
        SKY_FLAG_EXP_ATMOSPHERE, SkyMaterial, SkyRenderState, SkySurface, SkyView,
        update_sky_system,
    };
    use crate::render::visual_lab::{VisualLabConfig, VisualLabRuntimeAssets};
    use crate::vfx::MapFogSettings;

    fn assert_grading_bit_identical(a: &ColorGrading, b: &ColorGrading) {
        assert_eq!(a.global.exposure.to_bits(), b.global.exposure.to_bits());
        assert_eq!(
            a.global.temperature.to_bits(),
            b.global.temperature.to_bits()
        );
        assert_eq!(a.global.tint.to_bits(), b.global.tint.to_bits());
        assert_eq!(a.global.hue.to_bits(), b.global.hue.to_bits());
        assert_eq!(
            a.global.post_saturation.to_bits(),
            b.global.post_saturation.to_bits()
        );
        assert_eq!(a.global.midtones_range, b.global.midtones_range);
        for (sa, sb) in a.all_sections().zip(b.all_sections()) {
            assert_eq!(sa.saturation.to_bits(), sb.saturation.to_bits());
            assert_eq!(sa.contrast.to_bits(), sb.contrast.to_bits());
            assert_eq!(sa.gamma.to_bits(), sb.gamma.to_bits());
            assert_eq!(sa.gain.to_bits(), sb.gain.to_bits());
            assert_eq!(sa.lift.to_bits(), sb.lift.to_bits());
        }
    }

    #[test]
    fn mood_params_stay_within_safe_readability_bounds_and_are_finite() {
        assert!(mood_params(VisualLabMoodPreset::Map).is_none());

        for preset in VisualLabMoodPreset::ALL {
            if preset == VisualLabMoodPreset::Map {
                continue;
            }
            let p = mood_params(preset).expect("non-map preset has params");
            assert!(p.temperature.is_finite());
            assert!(p.tint.is_finite());
            assert!(p.post_saturation.is_finite() && p.post_saturation >= 0.4);
            assert!(
                p.exposure_delta.is_finite()
                    && (MIN_SAFE_EXPOSURE_DELTA..=MAX_SAFE_EXPOSURE_DELTA)
                        .contains(&p.exposure_delta),
                "{preset:?} exposure_delta out of safe bounds: {}",
                p.exposure_delta
            );
            assert!(
                p.shadows_gain.is_finite()
                    && (MIN_SAFE_SHADOWS_GAIN..=MAX_SAFE_SHADOWS_GAIN).contains(&p.shadows_gain),
                "{preset:?} shadows_gain risks crushed blacks: {}",
                p.shadows_gain
            );
            assert!(p.highlights_gain.is_finite() && p.highlights_gain > 0.7);
            assert!(
                p.midtones_gamma_scale.is_finite()
                    && (0.85..=1.15).contains(&p.midtones_gamma_scale)
            );
            assert!(p.sky_horizon_tint.is_finite());
            assert!((0.0..=1.0).contains(&p.sky_horizon_mix));
            assert!(p.fog_tint.is_finite());
            assert!((0.0..=1.0).contains(&p.fog_mix));
            assert!(p.sun_color_tint.is_finite() && p.sun_color_tint.min_element() > 0.5);
            assert!(p.sun_illuminance_scale.is_finite() && p.sun_illuminance_scale > 0.5);
        }
    }

    #[test]
    fn compose_color_grading_preserves_brightness_calibration_and_is_bit_exact_for_map() {
        let brightness = BrightnessSettings {
            gamma: 1.65,
            intensity: 1.4,
            map_overbright_bits: 2,
            overbright_bits: 0,
        };
        let baseline = brightness.color_grading();
        let map_composed = compose_color_grading(&brightness, VisualLabMoodPreset::Map);
        assert_grading_bit_identical(&baseline, &map_composed);

        for preset in [
            VisualLabMoodPreset::GoldenHour,
            VisualLabMoodPreset::Overcast,
            VisualLabMoodPreset::Moonlit,
            VisualLabMoodPreset::WarFilm,
        ] {
            let p = mood_params(preset).unwrap();
            let composed = compose_color_grading(&brightness, preset);
            assert!(
                (composed.global.exposure - (baseline.global.exposure + p.exposure_delta)).abs()
                    < 1e-6
            );
            assert!((composed.global.temperature - p.temperature).abs() < 1e-6);
            assert!((composed.global.tint - p.tint).abs() < 1e-6);
            assert!((composed.global.post_saturation - p.post_saturation).abs() < 1e-6);
            // Shadows/highlights keep the user's r_gamma directly; midtones scale proportionally.
            assert_eq!(
                composed.shadows.gamma.to_bits(),
                baseline.shadows.gamma.to_bits()
            );
            assert_eq!(
                composed.highlights.gamma.to_bits(),
                baseline.highlights.gamma.to_bits()
            );
            assert!(
                (composed.midtones.gamma - (baseline.midtones.gamma * p.midtones_gamma_scale))
                    .abs()
                    < 1e-6
            );
            assert!(composed.shadows.gain >= MIN_SAFE_SHADOWS_GAIN);
        }
    }

    #[test]
    fn fog_sky_and_sun_helpers_modulate_and_restore_bit_identically() {
        let base_fog = Vec3::new(0.42, 0.45, 0.50);
        assert_eq!(
            apply_mood_to_fog_color(base_fog, VisualLabMoodPreset::Map),
            base_fog
        );
        let golden_fog = apply_mood_to_fog_color(base_fog, VisualLabMoodPreset::GoldenHour);
        assert!(golden_fog.x > base_fog.x && golden_fog.z < base_fog.z);

        let base_sky = Vec3::new(0.25, 0.35, 0.50);
        assert_eq!(
            apply_mood_to_sky_horizon(base_sky, VisualLabMoodPreset::Map),
            base_sky
        );
        let moonlit_sky = apply_mood_to_sky_horizon(base_sky, VisualLabMoodPreset::Moonlit);
        assert!(moonlit_sky.x < base_sky.x && moonlit_sky.z > moonlit_sky.x);

        let base_sun = Color::srgb(1.0, 0.96, 0.88);
        assert_eq!(
            apply_mood_to_sun_color(base_sun, VisualLabMoodPreset::Map),
            base_sun
        );
        let golden_sun =
            apply_mood_to_sun_color(base_sun, VisualLabMoodPreset::GoldenHour).to_linear();
        let base_sun_lin = base_sun.to_linear();
        assert!(golden_sun.blue < base_sun_lin.blue);
    }

    #[test]
    fn headless_mood_round_trip_restores_grading_fog_sky_and_keeps_sun_direction() {
        let brightness = BrightnessSettings {
            gamma: 1.5,
            intensity: 1.25,
            ..BrightnessSettings::default()
        };
        let sun_tf = Transform::from_rotation(Quat::from_euler(EulerRot::YXZ, 0.7, -0.65, 0.0));
        let base_sun_color = Color::srgb(1.0, 0.95, 0.86);
        let base_fog = FogSpec {
            color: Vec3::new(0.45, 0.48, 0.52),
            mode: FogMode::Linear {
                start: 0.0,
                end: 4096.0,
            },
        };

        let mut app = App::new();
        app.init_resource::<Time>()
            .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
            .insert_resource(RenderCvarState {
                brightness,
                ..RenderCvarState::default()
            })
            .init_resource::<GlobalAmbientLight>()
            .init_resource::<DirectionalLightShadowMap>()
            .init_resource::<LoadedMapAssets>()
            .insert_resource(VisualLabConfig::all_off())
            .insert_resource(VisualLabRuntimeAssets {
                has_sun: true,
                sky_horizon_tint: Vec3::new(0.30, 0.36, 0.48),
                ..Default::default()
            })
            .insert_resource(GlobalFogState {
                map: Some(base_fog),
                ..Default::default()
            })
            .insert_resource(MapFogSettings { fog: None })
            .init_resource::<SkyRenderState>()
            .init_resource::<Assets<SkyMaterial>>()
            .add_systems(
                Update,
                (
                    apply_render_settings_system,
                    sync_global_fog_system,
                    update_sky_system,
                ),
            );

        let cam = app
            .world_mut()
            .spawn((Camera3d::default(), Transform::default()))
            .id();
        let sun = app
            .world_mut()
            .spawn((
                DirectionalLight {
                    color: base_sun_color,
                    illuminance: 26_000.0,
                    ..default()
                },
                MapSunLight {
                    base_illuminance: 26_000.0,
                },
                sun_tf,
            ))
            .id();
        let sky_mat = app
            .world_mut()
            .resource_mut::<Assets<SkyMaterial>>()
            .add(SkyMaterial::default());
        app.world_mut().spawn((
            SkySurface {
                view: SkyView::Main,
                follow_camera: true,
                stages: Vec::new(),
                anim_frames: Vec::new(),
            },
            Transform::default(),
            MeshMaterial3d(sky_mat.clone()),
        ));

        // 1. Baseline frame (`mood = Map`, ET Gold HDR calibration).
        app.update();
        let baseline_grading = app.world().get::<ColorGrading>(cam).unwrap().clone();
        assert_grading_bit_identical(
            &baseline_grading,
            &compose_etgold_hdr_color_grading(&brightness, VisualLabMoodPreset::Map, 0.0, 0.0),
        );
        let baseline_fog_color = app
            .world()
            .resource::<MapFogSettings>()
            .fog
            .as_ref()
            .unwrap()
            .color;
        assert_eq!(baseline_fog_color, base_fog.to_distance_fog().color);
        let baseline_sun_lux = app
            .world()
            .get::<DirectionalLight>(sun)
            .unwrap()
            .illuminance;
        let baseline_sun_col = app.world().get::<DirectionalLight>(sun).unwrap().color;
        assert_eq!(baseline_sun_col, base_sun_color);
        assert_eq!(
            app.world()
                .resource::<Assets<SkyMaterial>>()
                .get(&sky_mat)
                .unwrap()
                .params
                .flags
                & SKY_FLAG_EXP_ATMOSPHERE,
            0
        );

        // 2. Enable Visual Lab + GoldenHour: grading, fog, sky horizon, and sun tint all update,
        //    while sun Transform/direction remains untouched.
        {
            let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
            cfg.enabled = true;
            cfg.mood_preset = VisualLabMoodPreset::GoldenHour;
        }
        app.update();
        let golden_grading = app.world().get::<ColorGrading>(cam).unwrap().clone();
        assert_grading_bit_identical(
            &golden_grading,
            &compose_etgold_hdr_color_grading(
                &brightness,
                VisualLabMoodPreset::GoldenHour,
                0.0,
                0.0,
            ),
        );
        let golden_fog_color = app
            .world()
            .resource::<MapFogSettings>()
            .fog
            .as_ref()
            .unwrap()
            .color;
        assert_ne!(golden_fog_color, baseline_fog_color);
        let sky_p = app
            .world()
            .resource::<Assets<SkyMaterial>>()
            .get(&sky_mat)
            .unwrap()
            .params;
        assert_ne!(sky_p.flags & SKY_FLAG_EXP_ATMOSPHERE, 0);
        assert_eq!(sky_p.exp_sun.w, 0.0, "sky_atmosphere is off so no sun halo");
        assert!(sky_p.exp_horizon.w > 0.0);
        assert_ne!(
            app.world()
                .get::<DirectionalLight>(sun)
                .unwrap()
                .illuminance,
            baseline_sun_lux
        );
        assert_ne!(
            app.world().get::<DirectionalLight>(sun).unwrap().color,
            baseline_sun_col
        );
        assert_eq!(*app.world().get::<Transform>(sun).unwrap(), sun_tf);

        // 3. Return to Map: exact bit-for-bit restoration.
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .mood_preset = VisualLabMoodPreset::Map;
        app.update();
        assert_grading_bit_identical(
            app.world().get::<ColorGrading>(cam).unwrap(),
            &baseline_grading,
        );
        assert_eq!(
            app.world()
                .resource::<MapFogSettings>()
                .fog
                .as_ref()
                .unwrap()
                .color,
            baseline_fog_color
        );
        assert_eq!(
            app.world()
                .get::<DirectionalLight>(sun)
                .unwrap()
                .illuminance,
            baseline_sun_lux
        );
        assert_eq!(
            app.world().get::<DirectionalLight>(sun).unwrap().color,
            baseline_sun_col
        );
        assert_eq!(
            app.world()
                .resource::<Assets<SkyMaterial>>()
                .get(&sky_mat)
                .unwrap()
                .params
                .flags
                & SKY_FLAG_EXP_ATMOSPHERE,
            0
        );

        // 4. Re-enable Moonlit, then disable `r_expEnabled`: exact restoration.
        app.world_mut()
            .resource_mut::<VisualLabConfig>()
            .mood_preset = VisualLabMoodPreset::Moonlit;
        app.update();
        assert_ne!(
            app.world().get::<ColorGrading>(cam).unwrap(),
            &baseline_grading
        );
        app.world_mut().resource_mut::<VisualLabConfig>().enabled = false;
        app.update();
        assert_grading_bit_identical(
            app.world().get::<ColorGrading>(cam).unwrap(),
            &baseline_grading,
        );
        assert_eq!(
            app.world()
                .resource::<MapFogSettings>()
                .fog
                .as_ref()
                .unwrap()
                .color,
            baseline_fog_color
        );
        assert_eq!(
            app.world().get::<DirectionalLight>(sun).unwrap().color,
            baseline_sun_col
        );

        // 5. Re-enable `r_expEnabled` + WarFilm, then switch to Classic: exact baseline grading
        //    and fog restored, sun direction still untouched.
        {
            let mut cfg = app.world_mut().resource_mut::<VisualLabConfig>();
            cfg.enabled = true;
            cfg.mood_preset = VisualLabMoodPreset::WarFilm;
        }
        app.update();
        assert_ne!(
            app.world().get::<ColorGrading>(cam).unwrap(),
            &baseline_grading
        );
        app.world_mut()
            .resource_mut::<RenderSettings>()
            .set_preset(VisualPreset::Classic);
        app.update();
        assert_grading_bit_identical(
            app.world().get::<ColorGrading>(cam).unwrap(),
            &brightness.color_grading(),
        );
        assert_eq!(
            app.world()
                .resource::<MapFogSettings>()
                .fog
                .as_ref()
                .unwrap()
                .color,
            baseline_fog_color
        );
        assert_eq!(
            app.world().get::<DirectionalLight>(sun).unwrap().color,
            baseline_sun_col
        );
        assert_eq!(*app.world().get::<Transform>(sun).unwrap(), sun_tf);
    }
}
