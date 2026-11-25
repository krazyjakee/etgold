//! Visual presets (`Ultra`, `Enhanced`, `Classic`), HDR post-processing, and live-apply systems.

use bevy::camera::Hdr;
use bevy::core_pipeline::tonemapping::{DebandDither, Tonemapping};
use bevy::light::DirectionalLightShadowMap;
use bevy::pbr::{ScreenSpaceAmbientOcclusion, ScreenSpaceAmbientOcclusionQualityLevel};
use bevy::post_process::bloom::{Bloom, BloomCompositeMode, BloomPrefilter};
use bevy::prelude::*;

use super::image_quality::{BrightnessSettings, RenderCvarState};
use super::lighting::{MapPointLight, MapSunLight};
use super::sky::SkyPortalCamera;
use crate::ui::UiOverlays;

/// Material `lightmap_exposure` that cancels the camera's default [`bevy::camera::Exposure`]
/// (`EV100` 9.7: `2^-9.7 / 1.2`), so baked light decoded by
/// [`super::lighting::lightmap_texel_to_linear_hdr`] modulates textures exactly like ET's
/// gamma-space `texture * lightmap` (Classic uses exactly one unit).
pub const ET_UNIT_LIGHT_EXPOSURE: f32 = 998.1;

/// Selectable visual quality presets for ETGold's hybrid renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Reflect)]
pub enum VisualPreset {
    /// Maximum fidelity: HDR, TonyMcMapface tonemapping, Bloom, SSAO (`Msaa::Off` required by
    /// Bevy SSAO), 4096px CSM directional shadows, dual-octave reflective water, full point-light pool.
    Ultra,
    /// Balanced default: HDR, ACES Fitted tonemapping, subtle Bloom, 4x MSAA, 2048px CSM shadows,
    /// enhanced water ripples, and budgeted atmospheric point lights.
    #[default]
    Enhanced,
    /// Faithful Wolfenstein: Enemy Territory look: SDR, no bloom/SSAO/dynamic sun shadows,
    /// pure baked lightmaps + vertex lighting, flat classic water.
    Classic,
}

impl VisualPreset {
    /// Human-readable display label for HUD/menus.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Ultra => "Ultra",
            Self::Enhanced => "Enhanced",
            Self::Classic => "Classic",
        }
    }

    /// Cycle through presets (`Classic` -> `Enhanced` -> `Ultra` -> `Classic`).
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Classic => Self::Enhanced,
            Self::Enhanced => Self::Ultra,
            Self::Ultra => Self::Classic,
        }
    }

    /// Return the full calibrated parameter profile for this preset.
    #[must_use]
    pub const fn profile(self) -> PresetProfile {
        match self {
            Self::Ultra => PresetProfile {
                hdr_enabled: true,
                bloom_intensity: Some(0.18),
                tonemapping: Tonemapping::TonyMcMapface,
                deband_dither: DebandDither::Enabled,
                ssao_quality: Some(ScreenSpaceAmbientOcclusionQualityLevel::High),
                // Bevy 0.20 SSAO strictly requires Msaa::Off.
                msaa: Msaa::Off,
                directional_shadows: true,
                shadow_map_size: 4096,
                sun_illuminance_scale: 1.15,
                lightmap_exposure: 1.2 * ET_UNIT_LIGHT_EXPOSURE,
                ambient_brightness: 1900.0,
                water_quality: 1.0,
                max_point_lights: 32,
                procedural_normals: true,
            },
            Self::Enhanced => PresetProfile {
                hdr_enabled: true,
                bloom_intensity: Some(0.10),
                tonemapping: Tonemapping::AcesFitted,
                deband_dither: DebandDither::Enabled,
                ssao_quality: None,
                msaa: Msaa::Sample4,
                directional_shadows: true,
                shadow_map_size: 2048,
                sun_illuminance_scale: 1.0,
                lightmap_exposure: 1.2 * ET_UNIT_LIGHT_EXPOSURE,
                ambient_brightness: 1800.0,
                water_quality: 0.55,
                max_point_lights: 16,
                procedural_normals: true,
            },
            Self::Classic => PresetProfile {
                hdr_enabled: false,
                bloom_intensity: None,
                tonemapping: Tonemapping::None,
                deband_dither: DebandDither::Disabled,
                ssao_quality: None,
                msaa: Msaa::Sample4,
                directional_shadows: false,
                shadow_map_size: 1024,
                sun_illuminance_scale: 0.35,
                lightmap_exposure: ET_UNIT_LIGHT_EXPOSURE,
                ambient_brightness: 2200.0,
                water_quality: 0.0,
                max_point_lights: 0,
                procedural_normals: false,
            },
        }
    }
}

/// Concrete renderer parameter bundle derived from a [`VisualPreset`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PresetProfile {
    /// Whether cameras render into an intermediate HDR texture.
    pub hdr_enabled: bool,
    /// Optional bloom scattering intensity (`None` disables bloom).
    pub bloom_intensity: Option<f32>,
    /// Camera tonemapping operator.
    pub tonemapping: Tonemapping,
    /// Post-tonemapping debanding dither setting.
    pub deband_dither: DebandDither,
    /// Optional SSAO quality level (`None` disables SSAO).
    pub ssao_quality: Option<ScreenSpaceAmbientOcclusionQualityLevel>,
    /// Multi-sample anti-aliasing sample count (`Msaa::Off` when SSAO is active).
    pub msaa: Msaa,
    /// Whether the real-time directional sun casts cascaded shadows.
    pub directional_shadows: bool,
    /// Power-of-two resolution per CSM cascade.
    pub shadow_map_size: usize,
    /// Multiplier applied to the map sun's calibrated base illuminance.
    pub sun_illuminance_scale: f32,
    /// Multiplier applied to baked BSP lightmaps and vertex light in `Q3EnhancedMaterial`
    /// ([`ET_UNIT_LIGHT_EXPOSURE`] = stock ET brightness).
    pub lightmap_exposure: f32,
    /// Global ambient brightness (cd/m^2) for non-lightmapped dynamic entities.
    pub ambient_brightness: f32,
    /// Shader water quality in `[0.0, 1.0]` (`0.0` = flat classic, `0.55` = enhanced, `1.0` = ultra).
    pub water_quality: f32,
    /// Maximum active static world point lights spawned from BSP entities.
    pub max_point_lights: usize,
    /// Whether procedural Sobel normal maps are enabled by default.
    pub procedural_normals: bool,
}

/// Global rendering settings resource supporting live preset switching without restart.
#[derive(Resource, Debug, Clone, Reflect)]
#[reflect(Resource)]
pub struct RenderSettings {
    /// Active visual quality preset (`Enhanced` by default).
    pub preset: VisualPreset,
    /// Lightmap HDR overbright calibration factor used when decoding IBSP v47 lightmaps.
    pub lightmap_overbright: f32,
    /// Whether cluster-based BSP PVS culling is enabled.
    pub pvs_culling_enabled: bool,
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self {
            preset: VisualPreset::Enhanced,
            lightmap_overbright: super::lighting::DEFAULT_LIGHTMAP_OVERBRIGHT,
            pvs_culling_enabled: true,
        }
    }
}

impl RenderSettings {
    /// Create settings initialized to a specific [`VisualPreset`].
    #[must_use]
    pub fn with_preset(preset: VisualPreset) -> Self {
        Self {
            preset,
            ..Default::default()
        }
    }

    /// Return the active [`PresetProfile`].
    #[must_use]
    pub const fn profile(&self) -> PresetProfile {
        self.preset.profile()
    }

    /// Switch to a new [`VisualPreset`].
    pub fn set_preset(&mut self, preset: VisualPreset) {
        self.preset = preset;
    }

    /// Cycle to the next [`VisualPreset`].
    pub fn cycle_preset(&mut self) -> VisualPreset {
        self.preset = self.preset.next();
        self.preset
    }

    /// Effective baked lightmap exposure multiplier for the active preset.
    #[must_use]
    pub const fn lightmap_exposure(&self) -> f32 {
        self.preset.profile().lightmap_exposure
    }

    /// Effective water shader quality in `[0.0, 1.0]` for the active preset.
    #[must_use]
    pub const fn water_quality(&self) -> f32 {
        self.preset.profile().water_quality
    }
}

/// Construct a calibrated [`Bloom`] component for the given intensity.
#[must_use]
pub fn make_bloom(intensity: f32) -> Bloom {
    Bloom {
        intensity,
        low_frequency_boost: 0.6,
        low_frequency_boost_curvature: 0.9,
        high_pass_frequency: 1.0,
        prefilter: BloomPrefilter {
            threshold: 0.9,
            threshold_softness: 0.35,
        },
        composite_mode: BloomCompositeMode::EnergyConserving,
        ..Bloom::NATURAL
    }
}

/// Apply a [`PresetProfile`] directly to a camera entity via [`EntityCommands`].
pub fn apply_preset_to_camera(entity_commands: &mut EntityCommands<'_>, profile: &PresetProfile) {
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
        entity_commands.remove::<ScreenSpaceAmbientOcclusion>();
    }
}

/// Applies the live `r_gamma` / `r_intensity` brightness grading (#64) to a camera after its
/// preset. Classic (SDR, `Tonemapping::None`) cameras switch to HDR + `Tonemapping::Linear`
/// while grading is non-neutral, because Bevy only applies sectional colour grading in the
/// tonemapping post pass.
pub fn apply_brightness_to_camera(
    entity_commands: &mut EntityCommands<'_>,
    profile: &PresetProfile,
    brightness: &BrightnessSettings,
) {
    entity_commands.insert(brightness.color_grading());
    if !profile.hdr_enabled && !brightness.is_neutral_grading() {
        entity_commands.insert((Hdr, Tonemapping::Linear));
    }
}

/// Live-apply system synchronizing [`RenderSettings`] changes to cameras, shadows,
/// ambient lighting, and atmospheric point lights without restarting.
#[allow(clippy::too_many_arguments)]
pub fn apply_render_settings_system(
    mut commands: Commands,
    settings: Res<RenderSettings>,
    cvars: Option<Res<RenderCvarState>>,
    mut ambient: ResMut<GlobalAmbientLight>,
    mut shadow_map: ResMut<DirectionalLightShadowMap>,
    cameras: Query<
        (Entity, Ref<Camera3d>),
        (
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut sun_lights: Query<(&mut DirectionalLight, &MapSunLight)>,
    mut point_lights: Query<(&MapPointLight, &mut Visibility)>,
) {
    let settings_changed = settings.is_changed();
    let brightness = cvars
        .as_ref()
        .map_or_else(BrightnessSettings::default, |c| c.brightness);
    let brightness_changed = cvars.as_ref().is_some_and(|c| c.is_changed());
    let has_new_camera = cameras.iter().any(|(_, cam)| cam.is_added());
    if !settings_changed && !has_new_camera && !brightness_changed {
        return;
    }

    let profile = settings.profile();

    if brightness_changed && !settings_changed {
        // Brightness only: re-apply preset + grading so Classic can toggle HDR cleanly.
        for (cam_entity, _) in &cameras {
            let mut ec = commands.entity(cam_entity);
            apply_preset_to_camera(&mut ec, &profile);
            apply_brightness_to_camera(&mut ec, &profile, &brightness);
        }
        if !has_new_camera {
            return;
        }
    }

    if settings_changed {
        ambient.brightness = profile.ambient_brightness;
        ambient.affects_lightmapped_meshes = false;

        if shadow_map.size != profile.shadow_map_size {
            shadow_map.size = profile.shadow_map_size;
        }

        for (mut dir_light, sun_meta) in &mut sun_lights {
            dir_light.shadow_maps_enabled = profile.directional_shadows;
            dir_light.illuminance = sun_meta.base_illuminance * profile.sun_illuminance_scale;
        }

        for (point_meta, mut vis) in &mut point_lights {
            *vis = if point_meta.budget_rank < profile.max_point_lights {
                Visibility::Inherited
            } else {
                Visibility::Hidden
            };
        }

        for (cam_entity, _) in &cameras {
            let mut ec = commands.entity(cam_entity);
            apply_preset_to_camera(&mut ec, &profile);
            apply_brightness_to_camera(&mut ec, &profile, &brightness);
        }

        tracing::info!(
            preset = settings.preset.label(),
            hdr = profile.hdr_enabled,
            shadows = profile.directional_shadows,
            shadow_size = profile.shadow_map_size,
            ssao = profile.ssao_quality.is_some(),
            water_quality = profile.water_quality,
            "applied visual preset"
        );
    } else {
        for (cam_entity, cam_ref) in &cameras {
            if cam_ref.is_added() {
                let mut ec = commands.entity(cam_entity);
                apply_preset_to_camera(&mut ec, &profile);
                apply_brightness_to_camera(&mut ec, &profile, &brightness);
            }
        }
    }
}

/// Debug shortcut cycling the active [`VisualPreset`] on `Ctrl+Shift+F9` outside text/menu
/// capture. `F1`, `F2`, and `F3` are reserved for W:ET binds (`vote yes`, `vote no`, `ready`)
/// and never alter the visual preset; use `r_visualPreset` or the Settings UI instead.
pub fn preset_hotkey_system(
    keys: Res<ButtonInput<KeyCode>>,
    overlays: Option<Res<UiOverlays>>,
    mut settings: ResMut<RenderSettings>,
) {
    if overlays.is_some_and(|o| o.captures_cursor_or_keys()) {
        return;
    }
    let ctrl = keys.pressed(KeyCode::ControlLeft) || keys.pressed(KeyCode::ControlRight);
    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    if ctrl && shift && keys.just_pressed(KeyCode::F9) {
        settings.cycle_preset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_preset_is_enhanced() {
        let settings = RenderSettings::default();
        assert_eq!(settings.preset, VisualPreset::Enhanced);
        assert!(settings.pvs_culling_enabled);
        assert!(settings.lightmap_overbright > 1.0);
    }

    #[test]
    fn ultra_preset_disables_msaa_for_ssao_compatibility() {
        let ultra = VisualPreset::Ultra.profile();
        assert!(ultra.hdr_enabled);
        assert!(ultra.ssao_quality.is_some());
        assert_eq!(ultra.msaa, Msaa::Off);
        assert!(ultra.bloom_intensity.is_some());
        assert!(ultra.directional_shadows);
        assert_eq!(ultra.shadow_map_size, 4096);
        assert_eq!(ultra.water_quality, 1.0);
    }

    #[test]
    fn enhanced_preset_balances_hdr_bloom_and_csm() {
        let enhanced = VisualPreset::Enhanced.profile();
        assert!(enhanced.hdr_enabled);
        assert!(enhanced.ssao_quality.is_none());
        assert_eq!(enhanced.msaa, Msaa::Sample4);
        assert!(enhanced.bloom_intensity.is_some());
        assert!(enhanced.directional_shadows);
        assert_eq!(enhanced.shadow_map_size, 2048);
        assert!(enhanced.water_quality > 0.0 && enhanced.water_quality < 1.0);
        assert!(enhanced.max_point_lights > 0);
    }

    #[test]
    fn classic_preset_uses_sdr_no_postprocess_and_no_dynamic_shadows() {
        let classic = VisualPreset::Classic.profile();
        assert!(!classic.hdr_enabled);
        assert!(classic.bloom_intensity.is_none());
        assert!(classic.ssao_quality.is_none());
        assert_eq!(classic.tonemapping, Tonemapping::None);
        assert_eq!(classic.deband_dither, DebandDither::Disabled);
        assert!(!classic.directional_shadows);
        assert_eq!(classic.water_quality, 0.0);
        assert_eq!(classic.max_point_lights, 0);
        // Classic baked light is exactly one ET unit against Bevy's default camera exposure.
        let unit = classic.lightmap_exposure * bevy::camera::Exposure::default().exposure();
        assert!((unit - 1.0).abs() < 1e-3, "classic ET unit light = {unit}");
        assert!(!classic.procedural_normals);
    }

    #[test]
    fn preset_cycling_wraps_cleanly() {
        let mut settings = RenderSettings::with_preset(VisualPreset::Classic);
        assert_eq!(settings.cycle_preset(), VisualPreset::Enhanced);
        assert_eq!(settings.cycle_preset(), VisualPreset::Ultra);
        assert_eq!(settings.cycle_preset(), VisualPreset::Classic);
    }

    #[test]
    fn f1_f2_f3_do_not_mutate_render_settings_preset() {
        for initial in [
            VisualPreset::Classic,
            VisualPreset::Enhanced,
            VisualPreset::Ultra,
        ] {
            let mut app = App::new();
            app.init_resource::<ButtonInput<KeyCode>>()
                .init_resource::<UiOverlays>()
                .insert_resource(RenderSettings::with_preset(initial))
                .add_systems(Update, preset_hotkey_system);

            for key in [KeyCode::F1, KeyCode::F2, KeyCode::F3] {
                {
                    let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
                    keys.clear();
                    keys.press(key);
                }
                app.update();
                assert_eq!(
                    app.world().resource::<RenderSettings>().preset,
                    initial,
                    "pressing {key:?} must never mutate VisualPreset"
                );
            }
        }
    }

    #[test]
    fn ctrl_shift_f9_cycles_preset_only_outside_ui_capture() {
        let mut app = App::new();
        app.init_resource::<ButtonInput<KeyCode>>()
            .init_resource::<UiOverlays>()
            .insert_resource(RenderSettings::with_preset(VisualPreset::Enhanced))
            .add_systems(Update, preset_hotkey_system);

        // Plain F9 without Ctrl+Shift does nothing.
        {
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            keys.press(KeyCode::F9);
        }
        app.update();
        assert_eq!(
            app.world().resource::<RenderSettings>().preset,
            VisualPreset::Enhanced
        );

        // Blocked while console captures input.
        app.world_mut().resource_mut::<UiOverlays>().show_console = true;
        {
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            keys.clear();
            keys.press(KeyCode::ControlLeft);
            keys.press(KeyCode::ShiftLeft);
            keys.press(KeyCode::F9);
        }
        app.update();
        assert_eq!(
            app.world().resource::<RenderSettings>().preset,
            VisualPreset::Enhanced
        );

        // Uncaptured Ctrl+Shift+F9 cycles Enhanced -> Ultra.
        app.world_mut().resource_mut::<UiOverlays>().show_console = false;
        {
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            keys.clear();
            keys.press(KeyCode::ControlLeft);
            keys.press(KeyCode::ShiftLeft);
            keys.press(KeyCode::F9);
        }
        app.update();
        assert_eq!(
            app.world().resource::<RenderSettings>().preset,
            VisualPreset::Ultra
        );
    }
}
