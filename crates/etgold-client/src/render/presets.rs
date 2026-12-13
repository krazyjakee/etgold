//! Visual presets (`ET Gold`, `Classic`), HDR post-processing, and live-apply systems.

use bevy::core_pipeline::tonemapping::{DebandDither, Tonemapping};
use bevy::pbr::ScreenSpaceAmbientOcclusionQualityLevel;
use bevy::prelude::*;
use etgold_cvar::{CvarFlags, CvarRegistry};

use super::image_quality::BrightnessSettings;
use super::visual_lab::GraduatedEnhancements;
use crate::ui::GraphicsPreset;

mod apply;
mod sync;
#[cfg(test)]
mod tests;

pub(crate) use apply::{EGW_FLAT_AMBIENT_BRIGHTNESS, EGW_IBL_AMBIENT_BRIGHTNESS};
pub use apply::{
    apply_preset_to_camera, apply_render_settings_system, make_bloom, sun_cascade_config,
};
pub use sync::{preset_hotkey_system, sync_graphics_cvars_system, sync_render_scale_system};

/// Material `lightmap_exposure` that cancels the camera's default [`bevy::camera::Exposure`]
/// (`EV100` 9.7: `2^-9.7 / 1.2`), so baked light decoded by
/// [`super::lighting::lightmap_texel_to_linear_hdr`] modulates textures exactly like ET's
/// gamma-space `texture * lightmap` (Classic uses exactly one unit).
const ET_UNIT_LIGHT_EXPOSURE: f32 = 998.1;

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
/// (`r_textureStreaming`, `r_textureVramBudgetMb`), and the graduated `ET Gold` enhancement
/// cvars matching `preset` so the Settings UI and console stay synchronized when a preset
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

impl GraphicsPreset {
    /// Determines whether the preset-controlled graphics options and graduated `ET Gold`
    /// enhancements match `ET Gold`, `Classic`, or a `Custom` combination.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn detect(
        shadow_quality: i32,
        ssao: bool,
        bloom_intensity: f32,
        anti_aliasing: RenderAntiAliasing,
        water_quality: i32,
        particle_quality: i32,
        texture_streaming: bool,
        texture_vram_budget_mb: u32,
        graduated: GraduatedEnhancements,
    ) -> Self {
        if shadow_quality == 3
            && !ssao
            && bloom_intensity.abs() < 0.005
            && anti_aliasing == RenderAntiAliasing::Fxaa
            && water_quality == 2
            && particle_quality == 3
            && texture_streaming
            && texture_vram_budget_mb == 0
            && graduated == GraduatedEnhancements::et_gold()
        {
            Self::EtGold
        } else if shadow_quality == 0
            && !ssao
            && bloom_intensity.abs() < 0.005
            && anti_aliasing == RenderAntiAliasing::Off
            && water_quality == 0
            && particle_quality == 0
            && !texture_streaming
            && texture_vram_budget_mb == 0
            && graduated == GraduatedEnhancements::classic()
        {
            Self::Classic
        } else {
            Self::Custom
        }
    }
}

/// Selectable visual quality presets for ETGold's hybrid renderer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Reflect)]
pub enum VisualPreset {
    /// ET Gold (default): HDR, TonyMcMapface tonemapping, Bloom, SSAO (`Msaa::Off` required by
    /// Bevy SSAO), tight 3 x 2048px CSM directional shadows (3072 units; 4 cascades over 10 240
    /// units on large `.egw` worlds), dual-octave reflective water, full point-light pool.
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
                // and specular smoothly.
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
                // density near the player at a fraction of the shadow-pass cost.
                shadow_map_size: 2048,
                cascade_count: 3,
                shadow_max_distance: ULTRA_SHADOW_MAX_DISTANCE,
                sun_illuminance_scale: 1.10,
                lightmap_exposure: 1.08 * ET_UNIT_LIGHT_EXPOSURE,
                ambient_brightness: 940.0,
                water_quality: 1.0,
                // Budget 16 active PVS-ranked static point lights so indoor bunker corridors,
                // stairwells, and night streets stay warmly lit with PBR specular response (#214).
                max_point_lights: 16,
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
    /// `r_shadowDistance`: sun CSM far bound override in Quake units (`0` = automatic from the
    /// shadow quality and world size, see [`Self::profile_for_world`]). Survives preset switches.
    pub shadow_distance: f32,
    /// `r_lodDistanceScale`: multiplier on `.egw` LOD / HLOD / impostor / CDLOD switch distances
    /// (`1.0` = tier defaults; never touches the fairness-bound occluder distance).
    pub lod_distance_scale: f32,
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
            shadow_distance: 0.0,
            lod_distance_scale: 1.0,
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

    /// Return the active [`PresetProfile`] with any granular [`Self::overrides`] applied, for a
    /// stock BSP map (see [`Self::profile_for_world`]).
    #[must_use]
    pub fn profile(&self) -> PresetProfile {
        self.profile_for_world(false)
    }

    /// Return the active [`PresetProfile`] with any granular [`Self::overrides`] applied.
    ///
    /// `large_world` (an ETGold World `.egw` map is loaded) stretches High / Ultra sun shadows
    /// to [`LARGE_WORLD_SHADOW_CASCADES`] cascades over [`LARGE_WORLD_HIGH_SHADOW_MAX_DISTANCE`]
    /// / [`LARGE_WORLD_ULTRA_SHADOW_MAX_DISTANCE`] units; Low shadows keep their 2012-hardware
    /// budget. A positive [`Self::shadow_distance`] (`r_shadowDistance`) then overrides the
    /// far bound on every map.
    #[must_use]
    pub fn profile_for_world(&self, large_world: bool) -> PresetProfile {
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
                    // Ultra shadows.
                    profile.directional_shadows = true;
                    profile.shadow_map_size = 2048;
                    profile.cascade_count = 3;
                    profile.shadow_max_distance = ULTRA_SHADOW_MAX_DISTANCE;
                }
            }
        }

        if large_world && profile.directional_shadows {
            // No override: the preset's own shadows (`ET Gold` = Ultra).
            let quality = self.overrides.shadow_quality.unwrap_or(3);
            if let Some((cascades, distance)) = large_world_shadow_cascades(quality) {
                profile.cascade_count = profile.cascade_count.max(cascades);
                profile.shadow_max_distance = profile.shadow_max_distance.max(distance);
            }
        }
        if profile.directional_shadows
            && let Some(distance) = sanitize_shadow_distance(self.shadow_distance)
        {
            profile.shadow_max_distance = distance;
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

    /// Whether `r_gamma` / `r_intensity` must be applied in-shader: the camera does not
    /// run Bevy's HDR tonemapping post pass while grading is non-neutral. HDR presets with
    /// tonemapping enabled grade in Bevy's tonemapping pass instead.
    #[must_use]
    pub fn sdr_shader_grading(&self) -> bool {
        let profile = self.profile();
        self.brightness_graded && !(profile.hdr_enabled && profile.tonemapping.is_enabled())
    }

    /// Resolve per-tier Native large-map performance budgets on top of the active visual preset.
    #[must_use]
    pub fn native_tier_settings(
        &self,
        tier: crate::hardware_profile::HardwareTier,
    ) -> NativeTierSettings {
        let mut settings = NativeTierSettings::for_tier(tier);
        let lod_scale = if self.preset == VisualPreset::Classic {
            self.lod_distance_scale * 0.75
        } else {
            self.lod_distance_scale
        };
        settings.egw = settings.egw.with_lod_distance_scale(lod_scale);
        if self.preset == VisualPreset::Classic {
            settings.max_smooth_anim_characters = settings.max_smooth_anim_characters.min(8);
        }
        settings
    }
}

/// Per-tier Native large-map performance budgets layered on top of [`VisualPreset`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NativeTierSettings {
    /// Hardware tier these budgets were calibrated for.
    pub tier: crate::hardware_profile::HardwareTier,
    /// ETGold World (`.egw`) CDLOD, HLOD cluster, and impostor budget.
    pub egw: super::egw_world::EgwRenderBudget,
    /// Distance (Quake units) beyond which skeletal character animation steps down to a throttled
    /// cadence.
    pub char_anim_throttle_distance: f32,
    /// Distance (Quake units) beyond which skeletal character evaluation freezes to a static pose
    /// silhouette (players remain rendered up to the server-enforced view distance).
    pub char_anim_freeze_distance: f32,
    /// Maximum number of near-field characters receiving continuous sub-frame smooth skinning.
    pub max_smooth_anim_characters: usize,
    /// Whether distant players swap to billboard impostors on this tier (`true` on `Low` /
    /// `Software`).
    pub player_impostors_enabled: bool,
    /// Total GPU VRAM budget cap (MiB) across textures, streamed terrain, and fixed render targets
    /// (`<= 1024 MiB` on `Low`).
    pub total_vram_budget_mb: u32,
}

impl NativeTierSettings {
    /// Calibrated Native large-map budgets for `tier`.
    #[must_use]
    pub const fn for_tier(tier: crate::hardware_profile::HardwareTier) -> Self {
        use crate::hardware_profile::HardwareTier;

        let (throttle, freeze, max_smooth, impostors) = match tier {
            HardwareTier::High => (4096.0, 24_576.0, 16, false),
            HardwareTier::Mid => (3072.0, 16_384.0, 12, false),
            HardwareTier::Low => (2048.0, 6144.0, 6, true),
            HardwareTier::Software => (1536.0, 4096.0, 4, true),
        };
        Self {
            tier,
            egw: super::egw_world::EgwRenderBudget::for_tier(tier),
            char_anim_throttle_distance: throttle,
            char_anim_freeze_distance: freeze,
            max_smooth_anim_characters: max_smooth,
            player_impostors_enabled: impostors,
            total_vram_budget_mb: tier.total_vram_budget_mb(),
        }
    }
}

/// Far bound of the last CSM cascade for the Classic / Enhanced presets (Quake units).
const DEFAULT_SHADOW_MAX_DISTANCE: f32 = 4096.0;
/// Far bound of the last CSM cascade for Ultra / `r_shadowQuality 3`.
pub const ULTRA_SHADOW_MAX_DISTANCE: f32 = 3072.0;

/// Sun CSM cascade count for High / Ultra shadows on large ETGold Worlds (`.egw`).
pub const LARGE_WORLD_SHADOW_CASCADES: usize = 4;
/// Far bound of the last CSM cascade for `r_shadowQuality 2` (High) on large ETGold Worlds.
pub const LARGE_WORLD_HIGH_SHADOW_MAX_DISTANCE: f32 = 8192.0;
/// Far bound of the last CSM cascade for `r_shadowQuality 3` (Ultra) on large ETGold Worlds.
pub const LARGE_WORLD_ULTRA_SHADOW_MAX_DISTANCE: f32 = 10_240.0;
/// Smallest accepted `r_shadowDistance` override (Quake units).
pub const MIN_SHADOW_DISTANCE: f32 = 1024.0;
/// Largest accepted `r_shadowDistance` override (Quake units).
pub const MAX_SHADOW_DISTANCE: f32 = 32_768.0;

/// `(cascades, far bound)` large-world sun shadows for `r_shadowQuality` `quality`, or `None`
/// to keep the stock-map profile (`0` = off, `1` = Low stays within its 2012-hardware budget).
#[must_use]
pub const fn large_world_shadow_cascades(quality: u8) -> Option<(usize, f32)> {
    let distance = match quality {
        0 | 1 => return None,
        2 => LARGE_WORLD_HIGH_SHADOW_MAX_DISTANCE,
        _ => LARGE_WORLD_ULTRA_SHADOW_MAX_DISTANCE,
    };
    Some((LARGE_WORLD_SHADOW_CASCADES, distance))
}

/// `r_shadowDistance` as a far-bound override: `None` for `0` / negative / non-finite
/// (automatic), otherwise clamped to [`MIN_SHADOW_DISTANCE`]`..=`[`MAX_SHADOW_DISTANCE`].
#[must_use]
pub fn sanitize_shadow_distance(value: f32) -> Option<f32> {
    if value.is_finite() && value > 0.0 {
        Some(value.clamp(MIN_SHADOW_DISTANCE, MAX_SHADOW_DISTANCE))
    } else {
        None
    }
}

#[cfg(test)]
mod native_tier_tests {
    use super::*;
    use crate::hardware_profile::HardwareTier;

    #[test]
    fn low_tier_native_settings_enforce_2012_budgets_and_fairness() {
        let low = NativeTierSettings::for_tier(HardwareTier::Low);
        let mid = NativeTierSettings::for_tier(HardwareTier::Mid);
        let high = NativeTierSettings::for_tier(HardwareTier::High);

        assert!(low.total_vram_budget_mb <= HardwareTier::LOW_MAX_TOTAL_VRAM_MB);
        assert!(low.player_impostors_enabled);
        assert!(!high.player_impostors_enabled);
        assert!(low.char_anim_throttle_distance < low.char_anim_freeze_distance);
        assert!(low.char_anim_freeze_distance < mid.char_anim_freeze_distance);
        assert!(mid.char_anim_freeze_distance < high.char_anim_freeze_distance);
        assert!(low.max_smooth_anim_characters < high.max_smooth_anim_characters);
        assert_eq!(
            low.egw.min_occluder_distance,
            high.egw.min_occluder_distance
        );

        let classic = RenderSettings::with_preset(VisualPreset::Classic);
        let classic_high = classic.native_tier_settings(HardwareTier::High);
        assert!(classic_high.max_smooth_anim_characters <= 8);
        assert_eq!(
            classic_high.egw.min_occluder_distance,
            high.egw.min_occluder_distance
        );
    }

    #[test]
    fn large_world_profile_stretches_high_and_ultra_shadows_only() {
        let with_quality = |quality: Option<u8>| RenderSettings {
            overrides: GraphicsOverrides {
                shadow_quality: quality,
                ..GraphicsOverrides::default()
            },
            ..RenderSettings::default()
        };

        // Stock BSP maps keep their current shadows.
        let stock = RenderSettings::default().profile();
        assert_eq!(stock.cascade_count, 3);
        assert_eq!(stock.shadow_max_distance, ULTRA_SHADOW_MAX_DISTANCE);
        assert_eq!(RenderSettings::default().profile_for_world(false), stock);

        // ET Gold default (Ultra) and `r_shadowQuality 3`: 4 cascades over 10 240 units.
        for settings in [RenderSettings::default(), with_quality(Some(3))] {
            let ultra = settings.profile_for_world(true);
            assert_eq!(ultra.cascade_count, LARGE_WORLD_SHADOW_CASCADES);
            assert_eq!(
                ultra.shadow_max_distance,
                LARGE_WORLD_ULTRA_SHADOW_MAX_DISTANCE
            );
            assert_eq!(ultra.shadow_map_size, stock.shadow_map_size);
            let cfg = sun_cascade_config(&ultra);
            assert_eq!(cfg.bounds.len(), LARGE_WORLD_SHADOW_CASCADES);
            assert_eq!(cfg.bounds[0], sun_cascade_config(&stock).bounds[0]);
        }

        let high = with_quality(Some(2)).profile_for_world(true);
        assert_eq!(high.cascade_count, LARGE_WORLD_SHADOW_CASCADES);
        assert_eq!(
            high.shadow_max_distance,
            LARGE_WORLD_HIGH_SHADOW_MAX_DISTANCE
        );

        // Low shadows keep the 2012-hardware budget; Off and Classic stay off.
        let low = with_quality(Some(1));
        assert_eq!(low.profile_for_world(true), low.profile());
        let off = with_quality(Some(0)).profile_for_world(true);
        assert!(!off.directional_shadows);
        let classic = RenderSettings::with_preset(VisualPreset::Classic);
        assert_eq!(classic.profile_for_world(true), classic.profile());
    }

    #[test]
    fn shadow_distance_cvar_overrides_reach_on_every_map() {
        let settings = RenderSettings {
            shadow_distance: 6000.0,
            ..RenderSettings::default()
        };
        assert_eq!(settings.profile().shadow_max_distance, 6000.0);
        let large = settings.profile_for_world(true);
        assert_eq!(large.shadow_max_distance, 6000.0);
        assert_eq!(large.cascade_count, LARGE_WORLD_SHADOW_CASCADES);

        assert_eq!(sanitize_shadow_distance(0.0), None);
        assert_eq!(sanitize_shadow_distance(-5.0), None);
        assert_eq!(sanitize_shadow_distance(f32::NAN), None);
        assert_eq!(sanitize_shadow_distance(10.0), Some(MIN_SHADOW_DISTANCE));
        assert_eq!(sanitize_shadow_distance(1.0e9), Some(MAX_SHADOW_DISTANCE));

        // Bevy's cascade builder asserts never trip on the clamped extremes.
        for distance in [MIN_SHADOW_DISTANCE, MAX_SHADOW_DISTANCE] {
            let profile = RenderSettings {
                shadow_distance: distance,
                ..RenderSettings::default()
            }
            .profile_for_world(true);
            let cfg = sun_cascade_config(&profile);
            assert!((cfg.bounds[cfg.bounds.len() - 1] - distance).abs() < 1.0);
        }
    }

    #[test]
    fn lod_distance_scale_pushes_native_switches_and_keeps_fairness() {
        let base = NativeTierSettings::for_tier(HardwareTier::High).egw;
        let settings = RenderSettings {
            lod_distance_scale: 1.5,
            ..RenderSettings::default()
        };
        let scaled = settings.native_tier_settings(HardwareTier::High).egw;
        assert_eq!(
            scaled.impostor_switch_distance,
            base.impostor_switch_distance * 1.5
        );
        assert_eq!(scaled.min_occluder_distance, base.min_occluder_distance);
        let defaults = RenderSettings::default();
        let unscaled = defaults.native_tier_settings(HardwareTier::High).egw;
        assert_eq!(unscaled, base);

        // High / Mid push switches out further than Low, which keeps its 2012 budget.
        let mid = NativeTierSettings::for_tier(HardwareTier::Mid).egw;
        let low = NativeTierSettings::for_tier(HardwareTier::Low).egw;
        assert!(base.impostor_switch_distance > mid.impostor_switch_distance);
        assert!(mid.impostor_switch_distance > low.impostor_switch_distance);
        assert!(base.hlod_switch_distance > mid.hlod_switch_distance);
        assert!(mid.hlod_switch_distance > low.hlod_switch_distance);
        assert_eq!(low.cdlod_base_distance, 1024.0);
        assert_eq!(low.hlod_switch_distance, 4096.0);
        assert_eq!(low.impostor_switch_distance, 5_120.0);
    }
}
