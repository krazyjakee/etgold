//! Visual presets (`ET Gold`, `Classic`), HDR post-processing, and live-apply systems.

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
use bevy::window::PrimaryWindow;
use etgold_cvar::{CvarFlags, CvarRegistry};

use super::bsp_loader::LoadedMapAssets;
use super::image_quality::{BrightnessSettings, RenderCvarState};
use super::lighting::{MapPointLight, MapSunLight};
use super::sky::SkyPortalCamera;
use super::visual_lab::mood::{
    apply_mood_to_sun_color, compose_color_grading, compose_etgold_hdr_color_grading, mood_params,
};
use super::visual_lab::{VisualLabConfig, VisualLabMoodPreset, VisualLabTonemap};
use crate::ui::video::scale_factor_override_for;
use crate::ui::{CvarStore, UiOverlays};

/// Material `lightmap_exposure` that cancels the camera's default [`bevy::camera::Exposure`]
/// (`EV100` 9.7: `2^-9.7 / 1.2`), so baked light decoded by
/// [`super::lighting::lightmap_texel_to_linear_hdr`] modulates textures exactly like ET's
/// gamma-space `texture * lightmap` (Classic uses exactly one unit).
pub const ET_UNIT_LIGHT_EXPOSURE: f32 = 998.1;

/// Anti-aliasing mode applied to the primary 3D camera (`r_antialiasing`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Reflect)]
pub enum RenderAntiAliasing {
    /// No anti-aliasing (`"off"` / `"0"`).
    Off,
    /// Post-process Fast Approximate Anti-Aliasing (`"fxaa"` / `"1"`).
    #[default]
    Fxaa,
    /// 4x Multisample Anti-Aliasing (`"msaa4x"` / `"2"`). Falls back to `Msaa::Off` + `Fxaa`
    /// while SSAO is active because Bevy 0.20 SSAO requires `Msaa::Off`.
    Msaa4x,
}

impl RenderAntiAliasing {
    /// Parses `r_antialiasing` (`"off"`/`"0"`, `"fxaa"`/`"1"`, `"msaa4x"`/`"msaa"`/`"2"`).
    #[must_use]
    pub fn parse_cvar(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "0" => Some(Self::Off),
            "fxaa" | "1" => Some(Self::Fxaa),
            "msaa4x" | "msaa" | "4x" | "2" => Some(Self::Msaa4x),
            _ => None,
        }
    }

    /// Canonical cvar value for `r_antialiasing`.
    #[must_use]
    pub const fn cvar_value(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Fxaa => "fxaa",
            Self::Msaa4x => "msaa4x",
        }
    }
}

/// Optional per-control overrides layered over [`RenderSettings::preset`], driven by the
/// granular graphics cvars (`r_shadowQuality`, `r_ssao`, `r_bloomIntensity`, `r_antialiasing`,
/// `r_waterQuality`).
#[derive(Debug, Clone, Copy, PartialEq, Default, Reflect)]
pub struct GraphicsOverrides {
    /// `r_shadowQuality` (`0` = Off, `1` = Low, `2` = High, `3` = Ultra).
    pub shadow_quality: Option<u8>,
    /// `r_ssao` (`false` = disabled, `true` = enabled).
    pub ssao: Option<bool>,
    /// `r_bloomIntensity` (`0.0` = disabled, `(0.0..=1.0]` = HDR bloom intensity).
    pub bloom_intensity: Option<f32>,
    /// `r_antialiasing` (`Off`, `Fxaa`, `Msaa4x`).
    pub anti_aliasing: Option<RenderAntiAliasing>,
    /// `r_waterQuality` (`0` = Classic, `1` = Reflective, `2` = High).
    pub water_quality: Option<u8>,
}

/// Writes the 6 granular graphics cvars (`r_shadowQuality`, `r_ssao`, `r_bloomIntensity`,
/// `r_antialiasing`, `r_waterQuality`, `r_particleQuality`), HD texture streaming cvars
/// (`r_textureStreaming`, `r_textureVramBudgetMb`, `#18`), and the graduated `ET Gold` enhancement
/// cvars (`#13`) matching `preset` so the Settings UI and console stay synchronized when a preset
/// is selected.
pub fn write_preset_graphics_cvars(cvars: &mut CvarRegistry, preset: VisualPreset) {
    let (shadow, ssao, bloom, aa, water, particle, tex_streaming) = match preset {
        VisualPreset::EtGold => (3, false, 0.0_f32, RenderAntiAliasing::Fxaa, 2, 3, true),
        VisualPreset::Classic => (0, false, 0.0_f32, RenderAntiAliasing::Off, 0, 0, false),
    };
    let _ = cvars.set_i32("r_shadowQuality", shadow);
    let _ = cvars.set_bool("r_ssao", ssao);
    let _ = cvars.set("r_bloomIntensity", &format!("{bloom:.2}"));
    let _ = cvars.set("r_antialiasing", aa.cvar_value());
    let _ = cvars.set_i32("r_waterQuality", water);
    let _ = cvars.set_i32("r_particleQuality", particle);
    let stream_val = if tex_streaming { "1" } else { "0" };
    if cvars.get("r_textureStreaming").is_some() {
        let _ = cvars.set("r_textureStreaming", stream_val);
    } else {
        let _ = cvars.set_with_flags("r_textureStreaming", stream_val, CvarFlags::ARCHIVE);
    }
    if cvars.get("r_textureVramBudgetMb").is_some() {
        let _ = cvars.set("r_textureVramBudgetMb", "0");
    } else {
        let _ = cvars.set_with_flags("r_textureVramBudgetMb", "0", CvarFlags::ARCHIVE);
    }
    super::visual_lab::write_graduated_visual_lab_cvars(cvars, preset);
}

/// Selectable visual quality presets for ETGold's hybrid renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Reflect)]
pub enum VisualPreset {
    /// ET Gold (default): HDR, TonyMcMapface tonemapping, Bloom, SSAO (`Msaa::Off` required by
    /// Bevy SSAO), tight 3 x 2048px CSM directional shadows (3072 units), dual-octave reflective
    /// water, full point-light pool.
    #[default]
    EtGold,
    /// Faithful Wolfenstein: Enemy Territory look: SDR, no bloom/SSAO/dynamic sun shadows,
    /// pure baked lightmaps + vertex lighting, flat classic water.
    Classic,
}

impl VisualPreset {
    /// Human-readable display label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::EtGold => "ET Gold",
            Self::Classic => "Classic",
        }
    }

    /// Canonical cvar value for `r_visualPreset`.
    #[must_use]
    pub const fn cvar_value(self) -> &'static str {
        match self {
            Self::EtGold => "etgold",
            Self::Classic => "classic",
        }
    }

    /// Parses a preset name from `r_visualPreset` or `--preset`, accepting legacy aliases
    /// (`ultra`, `enhanced`, `competitive`).
    #[must_use]
    pub fn from_cvar(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "etgold" | "et_gold" | "et-gold" | "et gold" | "ultra" | "enhanced" => {
                Some(Self::EtGold)
            }
            "classic" | "competitive" => Some(Self::Classic),
            _ => None,
        }
    }

    /// Cycle through presets (`Classic` <-> `ET Gold`).
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Classic => Self::EtGold,
            Self::EtGold => Self::Classic,
        }
    }

    /// Return the full calibrated parameter profile for this preset.
    #[must_use]
    pub const fn profile(self) -> PresetProfile {
        match self {
            Self::EtGold => PresetProfile {
                hdr_enabled: true,
                // Opt-in via `r_bloomIntensity` (System -> Graphics / Visual Lab Deprecated);
                // skips 16 per-frame mip render passes by default.
                bloom_intensity: None,
                // Neutral zero-toe-crush display transform: stays identity through Gold Rush
                // night shadows & midtones while rolling off un-clamped HDR lightmap peaks (> 1.0)
                // and specular smoothly (#11).
                tonemapping: Tonemapping::TonyMcMapface,
                deband_dither: DebandDither::Enabled,
                // Opt-in via `r_ssao` (System -> Graphics / Visual Lab Deprecated); baked Q3Map2
                // radiosity lightmaps already carry corner AO, and leaving SSAO off avoids a
                // full-scene normal-mapped geometry prepass + 3 compute passes and unlocks MSAA 4x.
                ssao_quality: None,
                msaa: Msaa::Off,
                fxaa_enabled: true,
                directional_shadows: true,
                // Three 2048px cascades over a tighter range beat four 4096px ones on texel
                // density near the player at a fraction of the shadow-pass cost (#213).
                shadow_map_size: 2048,
                cascade_count: 3,
                shadow_max_distance: ULTRA_SHADOW_MAX_DISTANCE,
                sun_illuminance_scale: 1.10,
                lightmap_exposure: 1.08 * ET_UNIT_LIGHT_EXPOSURE,
                ambient_brightness: 940.0,
                water_quality: 1.0,
                // Trim static unshadowed point lights from 32 -> 8 (static lights are already
                // baked into lightmaps and the lightgrid; combat explosions use CombatLightPool).
                max_point_lights: 8,
                procedural_normals: true,
            },
            Self::Classic => PresetProfile {
                hdr_enabled: false,
                bloom_intensity: None,
                tonemapping: Tonemapping::None,
                deband_dither: DebandDither::Disabled,
                ssao_quality: None,
                // SDR fast path: matches `write_preset_graphics_cvars` (`r_antialiasing off`).
                msaa: Msaa::Off,
                fxaa_enabled: false,
                directional_shadows: false,
                shadow_map_size: 1024,
                cascade_count: 1,
                shadow_max_distance: DEFAULT_SHADOW_MAX_DISTANCE,
                sun_illuminance_scale: 0.35,
                lightmap_exposure: ET_UNIT_LIGHT_EXPOSURE,
                ambient_brightness: 960.0,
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
    /// Whether post-process FXAA is attached to the camera.
    pub fxaa_enabled: bool,
    /// Whether the real-time directional sun casts cascaded shadows.
    pub directional_shadows: bool,
    /// Power-of-two resolution per CSM cascade.
    pub shadow_map_size: usize,
    /// Number of CSM cascades (`1..=4`).
    pub cascade_count: usize,
    /// Far bound of the last CSM cascade (Quake units).
    pub shadow_max_distance: f32,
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

/// Global rendering settings resource supporting live preset switching and granular graphics
/// cvar overrides without restart.
#[derive(Resource, Debug, Clone, Reflect)]
#[reflect(Resource)]
pub struct RenderSettings {
    /// Active visual quality preset (`ET Gold` by default).
    pub preset: VisualPreset,
    /// Granular overrides layered over [`Self::preset`] from individual graphics cvars.
    pub overrides: GraphicsOverrides,
    /// Lightmap HDR overbright calibration factor used when decoding IBSP v47 lightmaps.
    pub lightmap_overbright: f32,
    /// Whether cluster-based BSP PVS culling is enabled.
    pub pvs_culling_enabled: bool,
    /// Display / render scale factor (`r_scale`, clamped `0.2..=4.0`).
    pub render_scale: f32,
    /// Whether `r_gamma` / `r_intensity` are non-neutral (mirrored from
    /// [`BrightnessSettings::is_neutral_grading`] by `image_quality::apply_brightness_system`).
    pub brightness_graded: bool,
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self {
            preset: VisualPreset::EtGold,
            overrides: GraphicsOverrides::default(),
            lightmap_overbright: super::lighting::DEFAULT_LIGHTMAP_OVERBRIGHT,
            pvs_culling_enabled: true,
            render_scale: 1.0,
            brightness_graded: !BrightnessSettings::default().is_neutral_grading(),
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

    /// Return the active [`PresetProfile`] with any granular [`Self::overrides`] applied.
    #[must_use]
    pub fn profile(&self) -> PresetProfile {
        let mut profile = self.preset.profile();

        if let Some(sq) = self.overrides.shadow_quality {
            match sq {
                0 => {
                    profile.directional_shadows = false;
                    profile.shadow_map_size = 1024;
                    profile.cascade_count = 1;
                }
                1 => {
                    profile.directional_shadows = true;
                    profile.shadow_map_size = 1024;
                    profile.cascade_count = 2;
                    profile.shadow_max_distance = DEFAULT_SHADOW_MAX_DISTANCE;
                }
                2 => {
                    profile.directional_shadows = true;
                    profile.shadow_map_size = 2048;
                    profile.cascade_count = 3;
                    profile.shadow_max_distance = DEFAULT_SHADOW_MAX_DISTANCE;
                }
                _ => {
                    // Ultra shadows (#213).
                    profile.directional_shadows = true;
                    profile.shadow_map_size = 2048;
                    profile.cascade_count = 3;
                    profile.shadow_max_distance = ULTRA_SHADOW_MAX_DISTANCE;
                }
            }
        }

        if let Some(ssao) = self.overrides.ssao {
            if ssao {
                profile.ssao_quality = Some(ScreenSpaceAmbientOcclusionQualityLevel::Medium);
                profile.hdr_enabled = true;
                if profile.tonemapping == Tonemapping::None {
                    profile.tonemapping = Tonemapping::AcesFitted;
                }
            } else {
                profile.ssao_quality = None;
            }
        }

        if let Some(bloom) = self.overrides.bloom_intensity {
            let intensity = if bloom.is_finite() {
                bloom.clamp(0.0, 1.0)
            } else {
                0.0
            };
            if intensity > 0.001 {
                profile.bloom_intensity = Some(intensity);
                if !profile.hdr_enabled {
                    profile.hdr_enabled = true;
                    if profile.tonemapping == Tonemapping::None {
                        profile.tonemapping = Tonemapping::AcesFitted;
                    }
                }
            } else {
                profile.bloom_intensity = None;
            }
        }

        if let Some(aa) = self.overrides.anti_aliasing {
            match aa {
                RenderAntiAliasing::Off => {
                    profile.msaa = Msaa::Off;
                    profile.fxaa_enabled = false;
                }
                RenderAntiAliasing::Fxaa => {
                    profile.msaa = Msaa::Off;
                    profile.fxaa_enabled = true;
                }
                RenderAntiAliasing::Msaa4x => {
                    profile.msaa = Msaa::Sample4;
                    profile.fxaa_enabled = false;
                }
            }
        }

        // Bevy 0.20 SSAO strictly requires `Msaa::Off`; fall back to FXAA when both are requested.
        if profile.ssao_quality.is_some() && profile.msaa != Msaa::Off {
            profile.msaa = Msaa::Off;
            profile.fxaa_enabled = true;
        }

        if let Some(wq) = self.overrides.water_quality {
            profile.water_quality = match wq {
                0 => 0.0,
                1 => 0.55,
                _ => 1.0,
            };
        }

        profile
    }

    /// Switch to a new [`VisualPreset`], clearing granular overrides so the preset takes full
    /// effect cleanly.
    pub fn set_preset(&mut self, preset: VisualPreset) {
        self.preset = preset;
        self.overrides = GraphicsOverrides::default();
    }

    /// Cycle to the next [`VisualPreset`].
    pub fn cycle_preset(&mut self) -> VisualPreset {
        let next = self.preset.next();
        self.set_preset(next);
        self.preset
    }

    /// Effective baked lightmap exposure multiplier for the active preset.
    #[must_use]
    pub const fn lightmap_exposure(&self) -> f32 {
        self.preset.profile().lightmap_exposure
    }

    /// Effective water shader quality in `[0.0, 1.0]` for the active preset + overrides.
    #[must_use]
    pub fn water_quality(&self) -> f32 {
        self.profile().water_quality
    }

    /// Whether `r_gamma` / `r_intensity` must be applied in-shader (#208): the camera does not
    /// run Bevy's HDR tonemapping post pass while grading is non-neutral. HDR presets with
    /// tonemapping enabled grade in Bevy's tonemapping pass instead (#366).
    #[must_use]
    pub fn sdr_shader_grading(&self) -> bool {
        let profile = self.profile();
        self.brightness_graded && !(profile.hdr_enabled && profile.tonemapping.is_enabled())
    }
}

/// Far bound of the last CSM cascade for the Classic / Enhanced presets (Quake units).
pub const DEFAULT_SHADOW_MAX_DISTANCE: f32 = 4096.0;
/// Far bound of the last CSM cascade for Ultra / `r_shadowQuality 3` (#213).
pub const ULTRA_SHADOW_MAX_DISTANCE: f32 = 3072.0;

/// Map sun [`CascadeShadowConfig`] for `profile` (cascade count and far bound), tuned for
/// Quake-unit world scale.
#[must_use]
pub fn sun_cascade_config(profile: &PresetProfile) -> CascadeShadowConfig {
    CascadeShadowConfigBuilder {
        num_cascades: profile.cascade_count.max(1),
        minimum_distance: 4.0,
        first_cascade_far_bound: 384.0,
        maximum_distance: profile.shadow_max_distance,
        overlap_proportion: 0.2,
    }
    .build()
}

/// Scale mapping user-facing `r_bloomIntensity` (default `0.18`) to Bevy's additive [`Bloom`]
/// intensity (`~0.10` at default) so only true >1.0 HDR highlights gently bloom without creating
/// wide glare clouds around sconces and doorway lamps (#4, #11).
pub const BLOOM_INTENSITY_SCALE: f32 = 0.55;

/// Linear HDR prefilter threshold for [`make_bloom`]; paired with [`BLOOM_PREFILTER_SOFTNESS`]
/// (`knee = 0.25`) so pixels at or below `1.0` linear never leak into bloom (#4, #11).
pub const BLOOM_PREFILTER_THRESHOLD: f32 = 1.25;

/// Soft-knee fraction for [`BloomPrefilter::threshold_softness`] (`threshold - knee = 1.0`).
pub const BLOOM_PREFILTER_SOFTNESS: f32 = 0.20;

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
        // pixels are never dimmed by `(1 - intensity)` (#11).
        composite_mode: BloomCompositeMode::Additive,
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
    // foreground-safe refraction, above-water caustics, shoreline foam, and water SSR.
    if profile.water_quality >= 0.9 {
        entity_commands.insert(DepthPrepass);
    } else if profile.ssao_quality.is_none() {
        entity_commands.remove::<DepthPrepass>();
    }
}

/// Applies the live `r_gamma` / `r_intensity` brightness grading (#64) to a camera after its
/// preset.
///
/// HDR presets grade in Bevy's tonemapping post pass. SDR (Classic) cameras stay on the SDR
/// fast path (`Rgba8UnormSrgb`, `Msaa::Off`, `Tonemapping::None`, no post pass, #208): the
/// [`ColorGrading`](bevy::render::view::ColorGrading) is still attached so it reaches the view
/// uniform, and `q3_enhanced.wgsl` applies it in-shader (`Q3_FLAG_SDR_GRADING`, see
/// [`RenderSettings::sdr_shader_grading`]).
pub fn apply_brightness_to_camera(
    entity_commands: &mut EntityCommands<'_>,
    _profile: &PresetProfile,
    brightness: &BrightnessSettings,
) {
    entity_commands.insert(brightness.color_grading());
}

/// The camera-facing subset of a [`PresetProfile`] plus the brightness grading: the exact
/// inputs of [`apply_preset_to_camera`] / [`apply_brightness_to_camera`]. Cached by
/// [`apply_render_settings_system`] so unrelated `RenderSettings` / `RenderCvarState` writes
/// (`r_fastsky`, `r_flares`, a preset switch's follow-up cvar mirror, ...) never re-insert or
/// remove camera components (#218).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraPresetKey {
    hdr_enabled: bool,
    bloom_intensity: Option<f32>,
    tonemapping: Tonemapping,
    deband_dither: DebandDither,
    ssao_quality: Option<ScreenSpaceAmbientOcclusionQualityLevel>,
    msaa: Msaa,
    fxaa_enabled: bool,
    water_transmission: bool,
    water_depth_prepass: bool,
}

impl CameraPresetKey {
    /// Camera-facing fields of `profile`.
    #[must_use]
    pub const fn from_profile(profile: &PresetProfile) -> Self {
        Self {
            hdr_enabled: profile.hdr_enabled,
            bloom_intensity: profile.bloom_intensity,
            tonemapping: profile.tonemapping,
            deband_dither: profile.deband_dither,
            ssao_quality: profile.ssao_quality,
            msaa: profile.msaa,
            fxaa_enabled: profile.fxaa_enabled,
            water_transmission: profile.water_quality > 0.05,
            water_depth_prepass: profile.water_quality >= 0.9,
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
}

/// Live-apply system synchronizing [`RenderSettings`] changes to cameras, shadows,
/// ambient lighting, and atmospheric point lights without restarting.
///
/// Every write is diffed (#218): camera components are only re-inserted when their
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
    visual_lab_runtime: Option<Res<super::visual_lab::VisualLabRuntimeAssets>>,
    loaded_map: Option<Res<LoadedMapAssets>>,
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
        &MapSunLight,
        Option<&mut CascadeShadowConfig>,
    )>,
    mut point_lights: Query<(&MapPointLight, &mut Visibility)>,
    night: Option<Res<super::night::NightLighting>>,
    mut applied: Local<AppliedRenderSettings>,
) {
    let has_water = visual_lab_runtime
        .as_deref()
        .is_none_or(|rt| rt.water_surface_batches > 0);
    let water_depth_changed = applied.camera.is_some_and(|c| {
        c.water_depth_prepass != (settings.profile().water_quality >= 0.9 && has_water)
    });
    let settings_changed = settings.is_changed();
    let brightness_changed = cvars.as_ref().is_some_and(|c| c.is_changed());
    let mood_inputs_changed = visual_lab.as_ref().is_some_and(|v| v.is_changed())
        || loaded_map.as_ref().is_some_and(|m| m.is_changed());
    let night_changed = night.as_ref().is_some_and(|n| n.is_changed());
    let night_amount = night
        .as_deref()
        .map_or(0.0, super::night::NightLighting::effective_amount);
    let has_new_camera = cameras.iter().any(|(_, cam)| cam.is_added());
    let has_new_sun = sun_lights
        .iter()
        .any(|(entity, ..)| !applied.sun_base_colors.contains_key(&entity));
    if !settings_changed
        && !has_new_camera
        && !brightness_changed
        && !mood_inputs_changed
        && !has_new_sun
        && !water_depth_changed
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
    let mut profile = settings.profile();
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
        let night_bloom = super::night::NIGHT_BLOOM_INTENSITY * night_amount;
        profile.bloom_intensity = Some(
            profile
                .bloom_intensity
                .map_or(night_bloom, |user| user.max(night_bloom)),
        );
    }
    let mut camera_key = CameraPresetKey::from_profile(&profile);
    camera_key.water_depth_prepass = profile.water_quality >= 0.9 && has_water;
    let preset_dirty = applied.camera != Some(camera_key);
    let brightness_dirty = applied.brightness != Some(brightness);
    let mood_dirty = applied.mood != Some(mood);
    let tonemap_dirty = applied.tonemap != eff_vl.tonemap;
    let ao_dirty = applied.lightmap_ao_bits != eff_vl.lightmap_ao.to_bits();
    let hybrid_sun_dirty = applied.hybrid_sun_bits != eff_vl.hybrid_sun.to_bits();
    // Physical night eye-adaptation factor derived from the loaded map's base sun illuminance:
    // daylight/snow maps (Fuel Dump 2156, Oasis 1954, Battery 1549) stay at 0.0; moonlit/stormy
    // night maps (Gold Rush 739 -> 0.39, Radar 233 -> 1.0) receive calibrated EV lift so dark
    // maps stay competitively readable without milky pre-tonemap gamma washout.
    let night_factor = sun_lights.iter().next().map_or(0.0_f32, |(_, _, meta, _)| {
        super::night::night_factor_from_sun_illuminance(meta.base_illuminance)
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
            apply_preset_to_camera(&mut ec, &profile);
            // Dry maps do not need `DepthPrepass` for water refraction/depth when SSAO is off.
            if !has_water && profile.ssao_quality.is_none() {
                ec.remove::<DepthPrepass>();
            }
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

    if settings_changed || mood_dirty || hybrid_sun_dirty || has_new_sun {
        if has_new_sun {
            applied
                .sun_base_colors
                .retain(|entity, _| sun_lights.contains(*entity));
        }
        let mood_sun_scale = mood_params(mood).map_or(1.0, |p| p.sun_illuminance_scale);
        for (sun_entity, mut dir_light, sun_meta, cascade_cfg) in &mut sun_lights {
            let base_color = *applied
                .sun_base_colors
                .entry(sun_entity)
                .or_insert(dir_light.color);
            // Scale hybrid real-time sun automatically by the map's sun intensity so stormy night
            // maps (Radar) keep 100% rich night lightmaps while sunny maps (Fuel Dump, Oasis,
            // Battery) get full crisp 2048px CSM shadows and PBR sunlight.
            let sun_ratio = ((sun_meta.base_illuminance - 300.0) / 1100.0).clamp(0.0, 1.0);
            let hybrid_eff = eff_vl.hybrid_sun * sun_ratio;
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
            if dir_light.shadow_maps_enabled != profile.directional_shadows
                || dir_light.illuminance != illuminance
                || dir_light.color != color
                || dir_light.affects_lightmapped_mesh_diffuse != hybrid_on
            {
                dir_light.shadow_maps_enabled = profile.directional_shadows;
                dir_light.illuminance = illuminance;
                dir_light.color = color;
                dir_light.affects_lightmapped_mesh_diffuse = hybrid_on;
            }
            if settings_changed && let Some(mut cfg) = cascade_cfg {
                let far = cfg.bounds.last().copied().unwrap_or(0.0);
                if cfg.bounds.len() != profile.cascade_count.max(1)
                    || (far - profile.shadow_max_distance).abs() > 1.0
                {
                    *cfg = sun_cascade_config(&profile);
                }
            }
        }
    }

    if !settings_changed {
        return;
    }

    if ambient.brightness != profile.ambient_brightness || ambient.affects_lightmapped_meshes {
        ambient.brightness = profile.ambient_brightness;
        ambient.affects_lightmapped_meshes = false;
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

/// Live-sync system mirroring the 5 granular renderer cvars (`r_shadowQuality`, `r_ssao`,
/// `r_bloomIntensity`, `r_antialiasing`, `r_waterQuality`) into [`RenderSettings::overrides`]
/// whenever an individual cvar changes, without being clobbered by `r_visualPreset`.
pub fn sync_graphics_cvars_system(
    cvars: Option<Res<CvarStore>>,
    mut settings: ResMut<RenderSettings>,
    mut last_counts: Local<Option<[u64; 5]>>,
) {
    let Some(cvars) = cvars else {
        return;
    };
    if last_counts.is_some() && !cvars.is_changed() {
        return;
    }

    const NAMES: [&str; 5] = [
        "r_shadowQuality",
        "r_ssao",
        "r_bloomIntensity",
        "r_antialiasing",
        "r_waterQuality",
    ];
    let reg = &cvars.0;
    let counts = NAMES.map(|n| reg.get(n).map_or(0, |c| c.modification_count()));
    let prev = *last_counts;
    *last_counts = Some(counts);

    let should_read = |idx: usize| -> bool {
        match prev {
            None => reg
                .get(NAMES[idx])
                .is_some_and(|c| c.modification_count() > 0 || c.value() != c.reset_value()),
            Some(old) => old[idx] != counts[idx],
        }
    };

    let mut next = settings.overrides;
    if should_read(0)
        && let Some(v) = reg.get_i32("r_shadowQuality")
    {
        next.shadow_quality = Some(v.clamp(0, 3) as u8);
    }
    if should_read(1)
        && let Some(v) = reg.get_bool("r_ssao")
    {
        next.ssao = Some(v);
    }
    if should_read(2)
        && let Some(v) = reg.get_f32("r_bloomIntensity").filter(|v| v.is_finite())
    {
        next.bloom_intensity = Some(v.clamp(0.0, 1.0));
    }
    if should_read(3)
        && let Some(aa) = reg
            .get_str("r_antialiasing")
            .and_then(RenderAntiAliasing::parse_cvar)
    {
        next.anti_aliasing = Some(aa);
    }
    if should_read(4)
        && let Some(v) = reg.get_i32("r_waterQuality")
    {
        next.water_quality = Some(v.clamp(0, 2) as u8);
    }

    if next != settings.overrides {
        // A preset switch writes its own graphics cvars (`write_preset_graphics_cvars`), so the
        // frame after `set_preset` mirrors them here as overrides that resolve to the very
        // same profile. Store those silently: flagging `RenderSettings` again would rerun
        // every preset consumer (cameras, lights, material sweeps) a second time (#218).
        let before = settings.profile();
        settings.bypass_change_detection().overrides = next;
        if settings.profile() != before {
            settings.set_changed();
        }
    }
}

/// Live-sync system mirroring `r_scale` into [`RenderSettings::render_scale`] and the primary
/// window's scale-factor override so `r_scale` changes take effect at runtime.
pub fn sync_render_scale_system(
    cvars: Option<Res<CvarStore>>,
    mut settings: ResMut<RenderSettings>,
    mut windows: Query<&mut Window, With<PrimaryWindow>>,
    mut last_mc: Local<Option<u64>>,
) {
    let Some(cvars) = cvars else {
        return;
    };
    if last_mc.is_some() && !cvars.is_changed() {
        return;
    }
    let Some(cvar) = cvars.0.get("r_scale") else {
        return;
    };
    let mc = cvar.modification_count();
    let should_apply = match *last_mc {
        None => mc > 0 || cvar.value() != cvar.reset_value(),
        Some(prev) => prev != mc,
    };
    *last_mc = Some(mc);
    if !should_apply {
        return;
    }
    let scale = cvar.as_f32();
    let clamped = if scale.is_finite() {
        scale.clamp(0.2, 4.0)
    } else {
        1.0
    };
    if (settings.render_scale - clamped).abs() > 1e-4 {
        settings.render_scale = clamped;
    }
    if let Ok(mut window) = windows.single_mut() {
        let base = window.resolution.base_scale_factor();
        window
            .resolution
            .set_scale_factor_override(scale_factor_override_for(base, clamped));
    }
}

/// Debug shortcut cycling the active [`VisualPreset`] on `Ctrl+Shift+F9` outside text/menu
/// capture. `F1`, `F2`, and `F3` are reserved for W:ET binds (`vote yes`, `vote no`, `ready`)
/// and never alter the visual preset; use `r_visualPreset` or the Settings UI instead.
pub fn preset_hotkey_system(
    keys: Res<ButtonInput<KeyCode>>,
    overlays: Option<Res<UiOverlays>>,
    mut settings: ResMut<RenderSettings>,
    mut cvars: Option<ResMut<CvarStore>>,
) {
    if overlays.is_some_and(|o| o.captures_cursor_or_keys()) {
        return;
    }
    let ctrl = keys.pressed(KeyCode::ControlLeft) || keys.pressed(KeyCode::ControlRight);
    let shift = keys.pressed(KeyCode::ShiftLeft) || keys.pressed(KeyCode::ShiftRight);
    if ctrl && shift && keys.just_pressed(KeyCode::F9) {
        let next = settings.cycle_preset();
        if let Some(cvars) = cvars.as_deref_mut() {
            let _ = cvars.0.set("r_visualPreset", next.cvar_value());
            write_preset_graphics_cvars(&mut cvars.0, next);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_preset_is_et_gold() {
        let settings = RenderSettings::default();
        assert_eq!(settings.preset, VisualPreset::EtGold);
        assert!(settings.pvs_culling_enabled);
        assert!(settings.lightmap_overbright > 1.0);
    }

    #[test]
    fn et_gold_preset_defaults_keep_shadows_water_and_lean_post_stack() {
        let et_gold = VisualPreset::EtGold.profile();
        assert!(et_gold.hdr_enabled);
        assert!(et_gold.ssao_quality.is_none());
        assert_eq!(et_gold.msaa, Msaa::Off);
        assert!(et_gold.fxaa_enabled);
        assert!(et_gold.bloom_intensity.is_none());
        assert!(et_gold.directional_shadows);
        assert_eq!(et_gold.shadow_map_size, 2048);
        assert_eq!(et_gold.cascade_count, 3);
        assert_eq!(et_gold.shadow_max_distance, ULTRA_SHADOW_MAX_DISTANCE);
        assert!((ULTRA_SHADOW_MAX_DISTANCE - 3072.0).abs() < 1e-3);
        let cfg = sun_cascade_config(&et_gold);
        assert_eq!(cfg.bounds.len(), 3);
        assert!((cfg.bounds[2] - ULTRA_SHADOW_MAX_DISTANCE).abs() < 1e-3);
        assert_eq!(et_gold.water_quality, 1.0);
        assert_eq!(et_gold.max_point_lights, 8);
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
        assert_eq!(settings.cycle_preset(), VisualPreset::EtGold);
        assert_eq!(settings.cycle_preset(), VisualPreset::Classic);
    }

    #[test]
    fn f1_f2_f3_do_not_mutate_render_settings_preset() {
        for initial in [VisualPreset::Classic, VisualPreset::EtGold] {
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
            .insert_resource(RenderSettings::with_preset(VisualPreset::EtGold))
            .add_systems(Update, preset_hotkey_system);

        // Plain F9 without Ctrl+Shift does nothing.
        {
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            keys.press(KeyCode::F9);
        }
        app.update();
        assert_eq!(
            app.world().resource::<RenderSettings>().preset,
            VisualPreset::EtGold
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
            VisualPreset::EtGold
        );

        // Uncaptured Ctrl+Shift+F9 cycles ET Gold -> Classic.
        app.world_mut().resource_mut::<UiOverlays>().show_console = false;
        {
            let mut keys = app.world_mut().resource_mut::<ButtonInput<KeyCode>>();
            keys.reset_all();
            keys.press(KeyCode::ControlLeft);
            keys.press(KeyCode::ShiftLeft);
            keys.press(KeyCode::F9);
        }
        app.update();
        assert_eq!(
            app.world().resource::<RenderSettings>().preset,
            VisualPreset::Classic
        );
    }

    #[test]
    fn granular_graphics_cvars_update_live_scene_without_clobbering_preset() {
        let mut app = App::new();
        app.init_resource::<CvarStore>()
            .init_resource::<RenderSettings>()
            .init_resource::<GlobalAmbientLight>()
            .init_resource::<DirectionalLightShadowMap>()
            .add_systems(
                Update,
                (
                    sync_graphics_cvars_system,
                    apply_render_settings_system.after(sync_graphics_cvars_system),
                ),
            );

        let cam = app.world_mut().spawn(Camera3d::default()).id();
        let sun = app
            .world_mut()
            .spawn((
                DirectionalLight::default(),
                MapSunLight {
                    base_illuminance: 26_000.0,
                },
                CascadeShadowConfig::default(),
            ))
            .id();
        app.update();

        // 1. r_shadowQuality 0 disables shadows; 3 enables Ultra 2048px 3-cascade shadows over
        //    3072 units.
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set_i32("r_shadowQuality", 0)
            .unwrap();
        app.update();
        assert!(
            !app.world()
                .get::<DirectionalLight>(sun)
                .unwrap()
                .shadow_maps_enabled
        );
        assert_eq!(
            app.world()
                .get::<CascadeShadowConfig>(sun)
                .unwrap()
                .bounds
                .len(),
            1
        );

        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set_i32("r_shadowQuality", 3)
            .unwrap();
        app.update();
        assert!(
            app.world()
                .get::<DirectionalLight>(sun)
                .unwrap()
                .shadow_maps_enabled
        );
        assert_eq!(
            app.world().resource::<DirectionalLightShadowMap>().size,
            2048
        );
        let bounds = &app.world().get::<CascadeShadowConfig>(sun).unwrap().bounds;
        assert_eq!(bounds.len(), 3);
        assert!((bounds[2] - ULTRA_SHADOW_MAX_DISTANCE).abs() < 1e-3);

        // 2. r_ssao 1 attaches SSAO and forces Msaa::Off (with FXAA fallback) for Bevy safety.
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set_bool("r_ssao", true)
            .unwrap();
        app.update();
        assert!(
            app.world()
                .get::<ScreenSpaceAmbientOcclusion>(cam)
                .is_some()
        );
        assert_eq!(*app.world().get::<Msaa>(cam).unwrap(), Msaa::Off);

        // 3. r_ssao 0 + r_antialiasing msaa4x switches to MSAA 4x without FXAA; fxaa switches
        //    to Fxaa + Msaa::Off; off removes both.
        {
            let mut reg = app.world_mut().resource_mut::<CvarStore>();
            reg.0.set_bool("r_ssao", false).unwrap();
            reg.0.set("r_antialiasing", "msaa4x").unwrap();
        }
        app.update();
        assert!(
            app.world()
                .get::<ScreenSpaceAmbientOcclusion>(cam)
                .is_none()
        );
        assert_eq!(*app.world().get::<Msaa>(cam).unwrap(), Msaa::Sample4);
        assert!(app.world().get::<Fxaa>(cam).is_none());

        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("r_antialiasing", "fxaa")
            .unwrap();
        app.update();
        assert_eq!(*app.world().get::<Msaa>(cam).unwrap(), Msaa::Off);
        assert!(app.world().get::<Fxaa>(cam).is_some());

        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("r_antialiasing", "off")
            .unwrap();
        app.update();
        assert_eq!(*app.world().get::<Msaa>(cam).unwrap(), Msaa::Off);
        assert!(app.world().get::<Fxaa>(cam).is_none());

        // 4. r_bloomIntensity drives camera Bloom component (scaled by `BLOOM_INTENSITY_SCALE`).
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set_f32("r_bloomIntensity", 0.65)
            .unwrap();
        app.update();
        assert!(
            (app.world().get::<Bloom>(cam).unwrap().intensity - make_bloom(0.65).intensity).abs()
                < 1e-4
        );

        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set_f32("r_bloomIntensity", 0.0)
            .unwrap();
        app.update();
        assert!(app.world().get::<Bloom>(cam).is_none());

        // 5. r_waterQuality updates RenderSettings::water_quality() live.
        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set_i32("r_waterQuality", 0)
            .unwrap();
        app.update();
        assert_eq!(
            app.world().resource::<RenderSettings>().water_quality(),
            0.0
        );

        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set_i32("r_waterQuality", 2)
            .unwrap();
        app.update();
        assert_eq!(
            app.world().resource::<RenderSettings>().water_quality(),
            1.0
        );

        // Preset remained ET Gold throughout granular tweaks.
        assert_eq!(
            app.world().resource::<RenderSettings>().preset,
            VisualPreset::EtGold
        );
    }

    fn preset_camera_app(preset: VisualPreset, brightness: BrightnessSettings) -> (App, Entity) {
        let mut app = App::new();
        app.insert_resource(RenderSettings::with_preset(preset))
            .insert_resource(RenderCvarState {
                brightness,
                ..RenderCvarState::default()
            })
            .init_resource::<GlobalAmbientLight>()
            .init_resource::<DirectionalLightShadowMap>()
            .add_systems(
                Update,
                (
                    super::super::image_quality::apply_brightness_system,
                    apply_render_settings_system
                        .after(super::super::image_quality::apply_brightness_system),
                ),
            );
        let cam = app.world_mut().spawn(Camera3d::default()).id();
        app.update();
        (app, cam)
    }

    #[test]
    fn classic_preset_keeps_sdr_fast_path_with_default_gamma() {
        // #208: `write_preset_graphics_cvars` and the Classic profile agree on no MSAA.
        let classic = VisualPreset::Classic.profile();
        assert_eq!(classic.msaa, Msaa::Off);
        assert!(!classic.fxaa_enabled);
        let mut reg = CvarRegistry::new();
        write_preset_graphics_cvars(&mut reg, VisualPreset::Classic);
        assert_eq!(reg.get_str("r_antialiasing"), Some("off"));
        assert_eq!(reg.get_bool("r_expIbl"), Some(false));
        assert_eq!(reg.get_str("r_expShadowFilter"), Some("inherit"));
        assert_eq!(reg.get_bool("r_expContactShadows"), Some(false));
        assert_eq!(reg.get_bool("r_textureStreaming"), Some(false));
        assert_eq!(reg.get_i32("r_textureVramBudgetMb"), Some(0));

        write_preset_graphics_cvars(&mut reg, VisualPreset::EtGold);
        assert_eq!(reg.get_bool("r_expIbl"), Some(true));
        assert_eq!(reg.get_str("r_expShadowFilter"), Some("gaussian"));
        assert_eq!(reg.get_bool("r_expContactShadows"), Some(true));
        assert_eq!(reg.get_bool("r_textureStreaming"), Some(true));
        assert_eq!(reg.get_i32("r_textureVramBudgetMb"), Some(0));

        // Stock r_gamma 1.3 is non-neutral, yet the Classic camera stays SDR with no
        // tonemapping post pass and no MSAA; grading is applied in-shader instead.
        let brightness = BrightnessSettings::default();
        assert!(!brightness.is_neutral_grading());
        let (app, cam) = preset_camera_app(VisualPreset::Classic, brightness);
        let world = app.world();
        assert!(world.get::<Hdr>(cam).is_none());
        assert_eq!(*world.get::<Tonemapping>(cam).unwrap(), Tonemapping::None);
        assert_eq!(*world.get::<Msaa>(cam).unwrap(), Msaa::Off);
        assert!(world.get::<Fxaa>(cam).is_none());
        assert!(world.get::<Bloom>(cam).is_none());
        let grading = world
            .get::<bevy::render::view::ColorGrading>(cam)
            .expect("grading reaches the view uniform");
        assert!((grading.midtones.gamma - 1.3).abs() < 1e-6);
        let settings = world.resource::<RenderSettings>();
        assert!(settings.brightness_graded);
        assert!(settings.sdr_shader_grading());
    }

    #[test]
    fn neutral_gamma_disables_sdr_shader_grading_and_hdr_presets_grade_in_post() {
        let neutral = BrightnessSettings {
            gamma: 1.0,
            ..BrightnessSettings::default()
        };
        let (app, cam) = preset_camera_app(VisualPreset::Classic, neutral);
        let settings = app.world().resource::<RenderSettings>();
        assert!(!settings.brightness_graded);
        assert!(!settings.sdr_shader_grading());
        assert!(app.world().get::<Hdr>(cam).is_none());

        // HDR presets keep grading in Bevy's tonemapping pass, never in-shader.
        let (app, cam) = preset_camera_app(VisualPreset::EtGold, BrightnessSettings::default());
        let world = app.world();
        assert!(world.get::<Hdr>(cam).is_some());
        assert_eq!(
            *world.get::<Tonemapping>(cam).unwrap(),
            Tonemapping::TonyMcMapface
        );
        assert_eq!(*world.get::<Msaa>(cam).unwrap(), Msaa::Off);
        assert!(world.get::<Fxaa>(cam).is_some());
        assert!(!world.resource::<RenderSettings>().sdr_shader_grading());

        // A bloom override turns Classic HDR, which moves grading back to the post pass.
        let mut settings = RenderSettings::with_preset(VisualPreset::Classic);
        settings.overrides.bloom_intensity = Some(0.3);
        assert!(settings.profile().hdr_enabled);
        assert_eq!(settings.profile().tonemapping, Tonemapping::AcesFitted);
        assert!(!settings.sdr_shader_grading());

        // An SSAO override on Classic also enables HDR and promotes tonemapping so grading
        // never silently drops (#366).
        let mut ssao_settings = RenderSettings::with_preset(VisualPreset::Classic);
        ssao_settings.overrides.ssao = Some(true);
        let ssao_profile = ssao_settings.profile();
        assert!(ssao_profile.hdr_enabled);
        assert_eq!(ssao_profile.tonemapping, Tonemapping::AcesFitted);
        assert!(!ssao_settings.sdr_shader_grading());
    }

    /// Change flags of the camera / settings / light state, sampled after the preset systems.
    #[derive(Resource, Default, Debug)]
    struct PresetChurn {
        settings_changed: bool,
        tonemapping_changed: bool,
        msaa_changed: bool,
        grading_changed: bool,
        sun_changed: bool,
        point_light_changed: bool,
    }

    fn record_preset_churn(
        settings: Res<RenderSettings>,
        cams: Query<
            (
                Ref<Tonemapping>,
                Ref<Msaa>,
                Ref<bevy::render::view::ColorGrading>,
            ),
            With<Camera3d>,
        >,
        suns: Query<Ref<DirectionalLight>>,
        points: Query<Ref<Visibility>, With<MapPointLight>>,
        mut churn: ResMut<PresetChurn>,
    ) {
        let (tonemapping, msaa, grading) = cams.single().expect("one camera");
        *churn = PresetChurn {
            settings_changed: settings.is_changed(),
            tonemapping_changed: tonemapping.is_changed(),
            msaa_changed: msaa.is_changed(),
            grading_changed: grading.is_changed(),
            sun_changed: suns.iter().any(|s| s.is_changed()),
            point_light_changed: points.iter().any(|v| v.is_changed()),
        };
    }

    #[test]
    fn steady_state_and_unrelated_cvars_leave_cameras_and_lights_untouched() {
        // #218: no camera insert / light write unless what they derive from changed.
        let mut app = App::new();
        let mut store = CvarStore::default();
        crate::ui::video::register_video_cvars(&mut store.0);
        app.insert_resource(store)
            .init_resource::<RenderSettings>()
            .init_resource::<RenderCvarState>()
            .init_resource::<GlobalAmbientLight>()
            .init_resource::<DirectionalLightShadowMap>()
            .init_resource::<PresetChurn>()
            .add_systems(
                Update,
                (
                    sync_graphics_cvars_system,
                    apply_render_settings_system,
                    record_preset_churn,
                )
                    .chain(),
            );
        app.world_mut().spawn(Camera3d::default());
        app.world_mut().spawn((
            DirectionalLight::default(),
            MapSunLight {
                base_illuminance: 26_000.0,
            },
            CascadeShadowConfig::default(),
        ));
        app.world_mut().spawn((
            MapPointLight {
                budget_rank: 0,
                static_rank: 0,
                is_fire: false,
                base_intensity: 1.0,
                base_color: Color::WHITE,
                flicker_phase: 0.0,
            },
            Visibility::Inherited,
        ));
        app.update();
        app.update();
        let churn = app.world().resource::<PresetChurn>();
        assert!(!churn.settings_changed && !churn.tonemapping_changed && !churn.sun_changed);

        // An unrelated `RenderCvarState` write (`r_fastsky`) re-inserts nothing.
        app.world_mut().resource_mut::<RenderCvarState>().fast_sky = true;
        app.update();
        let churn = app.world().resource::<PresetChurn>();
        assert!(!churn.tonemapping_changed && !churn.msaa_changed && !churn.grading_changed);

        // A brightness change only swaps the grading.
        app.world_mut()
            .resource_mut::<RenderCvarState>()
            .brightness
            .gamma = 1.0;
        app.update();
        let churn = app.world().resource::<PresetChurn>();
        assert!(churn.grading_changed);
        assert!(!churn.tonemapping_changed && !churn.msaa_changed);

        // A preset switch (UI path: `set_preset` + the preset's graphics cvars) applies once;
        // the follow-up cvar mirror resolves to the same profile and flags nothing.
        {
            let world = app.world_mut();
            world
                .resource_mut::<RenderSettings>()
                .set_preset(VisualPreset::Classic);
            write_preset_graphics_cvars(
                &mut world.resource_mut::<CvarStore>().0,
                VisualPreset::Classic,
            );
        }
        app.update();
        let churn = app.world().resource::<PresetChurn>();
        assert!(churn.settings_changed && churn.tonemapping_changed && churn.sun_changed);
        assert!(
            churn.point_light_changed,
            "Classic has no point-light budget"
        );
        app.update();
        let churn = app.world().resource::<PresetChurn>();
        assert!(
            !churn.settings_changed && !churn.tonemapping_changed && !churn.sun_changed,
            "{churn:?}"
        );
        let settings = app.world().resource::<RenderSettings>();
        assert_eq!(settings.overrides.shadow_quality, Some(0));
        assert_eq!(settings.profile(), VisualPreset::Classic.profile());
    }

    #[test]
    fn sync_render_scale_updates_settings_and_primary_window() {
        let mut app = App::new();
        let mut store = CvarStore::default();
        crate::ui::video::register_video_cvars(&mut store.0);
        app.insert_resource(store)
            .init_resource::<RenderSettings>()
            .add_systems(Update, sync_render_scale_system);

        let win = app
            .world_mut()
            .spawn((Window::default(), PrimaryWindow))
            .id();
        app.update();
        assert_eq!(app.world().resource::<RenderSettings>().render_scale, 1.0);
        assert_eq!(
            app.world()
                .get::<Window>(win)
                .unwrap()
                .resolution
                .scale_factor_override(),
            None
        );

        app.world_mut()
            .resource_mut::<CvarStore>()
            .0
            .set("r_scale", "0.75")
            .unwrap();
        app.update();
        assert!((app.world().resource::<RenderSettings>().render_scale - 0.75).abs() < 1e-4);
        assert_eq!(
            app.world()
                .get::<Window>(win)
                .unwrap()
                .resolution
                .scale_factor_override(),
            Some(0.75)
        );
    }

    #[test]
    fn make_bloom_targets_hdr_highlights_without_darkening_ldr_scene() {
        let et_gold = VisualPreset::EtGold.profile();
        let default_cvar = et_gold.bloom_intensity.expect("ET Gold enables bloom");
        let bloom = make_bloom(default_cvar);
        assert!(
            bloom.prefilter.threshold > 1.0,
            "bloom threshold must exceed 1.0 HDR so LDR walls never bloom"
        );
        let knee_start = bloom.prefilter.threshold * (1.0 - bloom.prefilter.threshold_softness);
        assert!(
            knee_start >= 1.0 - 1e-5,
            "bloom soft-knee must start at or above 1.0 linear, got {knee_start}"
        );
        assert!(
            bloom.low_frequency_boost <= 0.35,
            "low_frequency_boost must stay tight to avoid wide lamp haze, got {}",
            bloom.low_frequency_boost
        );
        assert_eq!(
            bloom.composite_mode,
            BloomCompositeMode::Additive,
            "prefiltered bloom must composite additively so non-blooming pixels never darken"
        );
        assert!(
            (0.08..=0.12).contains(&bloom.intensity),
            "default ET Gold bloom intensity should calibrate to ~0.10, got {}",
            bloom.intensity
        );
        assert_eq!(make_bloom(f32::NAN).intensity, 0.0);
        assert_eq!(et_gold.tonemapping, Tonemapping::TonyMcMapface);
        assert_eq!(
            VisualPreset::Classic.profile().tonemapping,
            Tonemapping::None
        );
    }
}
