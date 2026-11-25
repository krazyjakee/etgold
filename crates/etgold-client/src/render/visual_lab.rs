//! Visual Lab (M7, Issues #187–#202): opt-in copyright-safe experimental visual enhancements,
//! live custom-map diagnostics, sky-derived IBL cubemap synthesis, adaptive patch tessellation,
//! cosmetic PBR sidecar loading, and camera/lighting/material orchestration.
//!
//! All `r_exp*` cvars default to `0` / `"inherit"` (Off). When `r_expEnabled` is `0`, when
//! `VisualPreset::Classic` is active, or when the current map stem is listed in
//! `r_expDisabledMaps`, [`VisualLabConfig::effective`] returns an all-off [`EffectiveVisualLab`]
//! with zero runtime visual mutation.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bevy::anti_alias::contrast_adaptive_sharpening::ContrastAdaptiveSharpening;
use bevy::anti_alias::fxaa::Fxaa;
use bevy::anti_alias::smaa::{Smaa, SmaaPreset};
use bevy::anti_alias::taa::TemporalAntiAliasing;
use bevy::asset::RenderAssetUsages;
use bevy::camera::Hdr;
use bevy::core_pipeline::prepass::DepthPrepass;
use bevy::image::{ImageAddressMode, ImageFilterMode, ImageSampler, ImageSamplerDescriptor};
use bevy::light::{FogVolume, GeneratedEnvironmentMapLight, VolumetricFog, VolumetricLight};
use bevy::pbr::ScreenSpaceReflections;
use bevy::prelude::*;
use bevy::render::render_resource::{
    Extent3d, TextureDimension, TextureFormat, TextureViewDescriptor, TextureViewDimension,
};
use etgold_bsp::{BspMap, DEFAULT_PATCH_SUBDIVISIONS, FaceType};
use etgold_cvar::{CvarFlags, CvarRegistry};
use etgold_shader::normalize_shader_name;
use etgold_shader::sky::skybox_face_paths;
use image::{ImageFormat, RgbaImage};

use super::bsp_loader::{LoadedMapAssets, MapVfsResource, PvsCluster, decode_rgba_from_vfs};
use super::coords::et_to_bevy_normal;
use super::fog::GlobalFogState;
use super::lighting::{MapEntity, MapPointLight, MapSunLight, f32_to_f16_bits, find_map_sun_light};
use super::material::{
    Q3_EXP_FOLIAGE_BACKLIGHT, Q3_EXP_IBL, Q3_EXP_MICRO_DETAIL, Q3_EXP_POM,
    Q3_EXP_UNDERWATER_CAUSTICS, Q3_EXP_WATER_DEPTH, Q3_EXP_WEATHER_RAIN, Q3_EXP_WEATHER_SNOW,
    Q3_FLAG_IS_WATER, Q3_META_ALLOW_FOLIAGE_BACKLIGHT, Q3_META_ALLOW_MICRO_DETAIL,
    Q3_META_ALLOW_POM, Q3_META_BAKED_METAL, Q3EnhancedMaterial,
};
use super::presets::{RenderSettings, VisualPreset};
use super::sky::{SkyPortalCamera, SkyPortalState, select_sky_shader};
use crate::ui::CvarStore;
use crate::vfx::{CombatLightPool, SkyCeilingMap, WeatherConfig, WeatherKind};
use bevy::mesh::VertexAttributeValues;
use bevy_egui::{EguiContexts, egui};

/// Hard cap on simultaneous shadow-casting dynamic/fire point lights (`#191`).
pub const MAX_DYNAMIC_SHADOW_LIGHTS: usize = 2;

/// Projected patch vertex budget ceiling for adaptive Bezier tessellation (`#199`).
pub const MAX_ADAPTIVE_PATCH_VERTICES: usize = 250_000;

/// Allowed cosmetic-only PBR sidecar suffixes (`#202`). Never includes diffuse or alpha overrides.
pub const ALLOWED_PBR_SIDECAR_SUFFIXES: [&str; 4] = ["_n", "_r", "_m", "_h"];

/// Subdirectory under `fs_homepath` scanned for user-installed cosmetic PBR sidecar packs (`#202`).
pub const PBR_SIDECAR_SUBDIR: &str = "etgold_pbr";

/// All Visual Lab experimental cvars and their safe off-by-default values (`#187`–`#202`).
pub const VISUAL_LAB_CVARS: &[(&str, &str)] = &[
    // #187 Master switch & per-map opt-out
    ("r_expEnabled", "0"),
    ("r_expDisabledMaps", ""),
    // #188 Sky-derived IBL
    ("r_expIbl", "0"),
    ("r_expIblIntensity", "0.75"),
    // #189 Directional BSP lightgrid
    ("r_expDirLightgrid", "0"),
    // #190 Volumetric sun shafts
    ("r_expVolumetricFog", "0"),
    ("r_expVolumetricIntensity", "0.60"),
    // #191 Organic flame flicker & budgeted dynamic shadows
    ("r_expLightFlicker", "0"),
    ("r_expDynamicShadows", "0"),
    // #192 World-space procedural micro-detail
    ("r_expMicroDetail", "0"),
    ("r_expMicroDetailStrength", "0.45"),
    // #193 Multi-scale normals & POM
    ("r_expMultiScaleNormals", "0"),
    ("r_expPom", "0"),
    // #194 SkyCeilingMap weather wetness / snow glint
    ("r_expWeatherSurfaces", "0"),
    // #195 Foliage wind sway & backlight
    ("r_expFoliage", "0"),
    // #196 Depth-aware water & underwater caustics/ripple
    ("r_expWaterDepth", "0"),
    ("r_expUnderwaterFx", "0"),
    // #197 Screen-space reflections
    ("r_expSsr", "0"),
    // #198 SMAA / TAA & CAS sharpening
    ("r_expAaMode", "inherit"),
    ("r_expSharpen", "0.00"),
    // #199 Adaptive Bezier patch tessellation
    ("r_expPatchSubdivisions", "0"),
    // #200 Soft depth-blended particles & 3D casings / surface debris
    ("r_expSoftParticles", "0"),
    ("r_expCombatDebris", "0"),
    // #201 Sky-to-fog horizon blending & sun halo
    ("r_expSkyAtmosphere", "0"),
    // #202 Local cosmetic PBR sidecar loader
    ("r_expPbrSidecars", "0"),
];

/// Experimental anti-aliasing override mode (`r_expAaMode`, `#198`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Reflect)]
pub enum VisualLabAaMode {
    /// Defer to standard `r_antialiasing`.
    #[default]
    Inherit,
    /// Subpixel Morphological Anti-Aliasing (crisp edges, zero texture blur).
    Smaa,
    /// Temporal Anti-Aliasing (smooths fine normal/foliage shimmer; requires `Msaa::Off`).
    Taa,
}

impl VisualLabAaMode {
    /// Parses `r_expAaMode` (`"inherit"`/`"off"`/`"0"`, `"smaa"`/`"1"`, `"taa"`/`"2"`).
    #[must_use]
    pub fn parse_cvar(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "smaa" | "1" => Self::Smaa,
            "taa" | "2" => Self::Taa,
            _ => Self::Inherit,
        }
    }

    /// Canonical cvar value.
    #[must_use]
    pub const fn cvar_value(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Smaa => "smaa",
            Self::Taa => "taa",
        }
    }

    /// Human-readable label for Options UI.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Inherit => "Inherit (Standard AA)",
            Self::Smaa => "SMAA (Crisp)",
            Self::Taa => "TAA (Temporal)",
        }
    }
}

/// Live configuration mirrored from all `r_exp*` cvars (`#187`–`#202`).
#[derive(Resource, Debug, Clone, PartialEq, Reflect)]
#[reflect(Resource)]
pub struct VisualLabConfig {
    /// Master Visual Lab kill-switch (`r_expEnabled`, default `false`).
    pub enabled: bool,
    /// Comma/space-separated lowercase map stems opted out of Visual Lab (`r_expDisabledMaps`).
    pub disabled_maps: String,
    /// `#188`: Runtime sky-derived IBL cubemap.
    pub ibl: bool,
    /// `#188`: IBL intensity multiplier (`0.0..=2.0`).
    pub ibl_intensity: f32,
    /// `#189`: Directional BSP lightgrid shading for characters/weapons/props.
    pub dir_lightgrid: bool,
    /// `#190`: Volumetric sun shafts & local atmospheric scattering.
    pub volumetric_fog: bool,
    /// `#190`: Volumetric scattering intensity (`0.0..=2.0`).
    pub volumetric_intensity: f32,
    /// `#191`: Organic flame/torch light flicker.
    pub light_flicker: bool,
    /// `#191`: Budgeted dynamic shadows on closest high-priority fire/combat point lights.
    pub dynamic_shadows: bool,
    /// `#192`: Close-up world-space procedural micro-detail maps.
    pub micro_detail: bool,
    /// `#192`: Micro-detail strength (`0.0..=1.0`).
    pub micro_detail_strength: f32,
    /// `#193`: Multi-scale Gaussian procedural normal + height map generation (map reload).
    pub multi_scale_normals: bool,
    /// `#193`: Lightweight Parallax Occlusion Mapping on static architectural surfaces.
    pub pom: bool,
    /// `#194`: `SkyCeilingMap`-driven rain wetness/ripples & snow frost glint.
    pub weather_surfaces: bool,
    /// `#195`: Procedural wind sway & sun backlight translucency on foliage/banners.
    pub foliage: bool,
    /// `#196`: Depth-aware water absorption & shoreline foam.
    pub water_depth: bool,
    /// `#196`: Underwater caustics & subtle submerged lens ripple.
    pub underwater_fx: bool,
    /// `#197`: Screen-Space Reflections on smooth water/ice/metal/wet surfaces.
    pub ssr: bool,
    /// `#198`: Experimental SMAA / TAA override.
    pub aa_mode: VisualLabAaMode,
    /// `#198`: Contrast Adaptive Sharpening strength (`0.0..=1.0`, `0.0` = disabled).
    pub sharpen: f32,
    /// `#199`: Adaptive Bezier patch tessellation tier (`0` = stock, `1` = 1.5x, `2` = 2x).
    pub patch_subdivisions: u8,
    /// `#200`: Soft depth-blended smoke/fire/explosion particles.
    pub soft_particles: bool,
    /// `#200`: Procedural 3D brass cylinder casings & surface-matched impact debris.
    pub combat_debris: bool,
    /// `#201`: Atmospheric sky-to-fog horizon blending & `q3map_sun` halo.
    pub sky_atmosphere: bool,
    /// `#202`: Local client-side cosmetic PBR sidecar loader (`*_n`, `*_r`, `*_m`, `*_h`).
    pub pbr_sidecars: bool,
}

impl Default for VisualLabConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            disabled_maps: String::new(),
            ibl: false,
            ibl_intensity: 0.75,
            dir_lightgrid: false,
            volumetric_fog: false,
            volumetric_intensity: 0.60,
            light_flicker: false,
            dynamic_shadows: false,
            micro_detail: false,
            micro_detail_strength: 0.45,
            multi_scale_normals: false,
            pom: false,
            weather_surfaces: false,
            foliage: false,
            water_depth: false,
            underwater_fx: false,
            ssr: false,
            aa_mode: VisualLabAaMode::Inherit,
            sharpen: 0.0,
            patch_subdivisions: 0,
            soft_particles: false,
            combat_debris: false,
            sky_atmosphere: false,
            pbr_sidecars: false,
        }
    }
}

/// Normalized map stem helper (e.g., `"maps/Oasis.bsp"` -> `"oasis"`).
#[must_use]
pub fn canonical_map_stem(map_name: &str) -> String {
    let trimmed = map_name.trim().replace('\\', "/");
    let no_dir = trimmed.rsplit('/').next().unwrap_or(&trimmed);
    let no_ext = no_dir
        .strip_suffix(".bsp")
        .or_else(|| no_dir.strip_suffix(".BSP"))
        .unwrap_or(no_dir);
    no_ext.to_ascii_lowercase()
}

impl VisualLabConfig {
    /// Reads all `r_exp*` cvars from `reg`.
    #[must_use]
    pub fn from_registry(reg: &CvarRegistry) -> Self {
        let mut cfg = Self::default();
        if let Some(v) = reg.get_bool("r_expEnabled") {
            cfg.enabled = v;
        }
        if let Some(v) = reg.get_str("r_expDisabledMaps") {
            cfg.disabled_maps = v.trim().to_owned();
        }
        if let Some(v) = reg.get_bool("r_expIbl") {
            cfg.ibl = v;
        }
        if let Some(v) = reg.get_f32("r_expIblIntensity").filter(|v| v.is_finite()) {
            cfg.ibl_intensity = v.clamp(0.0, 2.0);
        }
        if let Some(v) = reg.get_bool("r_expDirLightgrid") {
            cfg.dir_lightgrid = v;
        }
        if let Some(v) = reg.get_bool("r_expVolumetricFog") {
            cfg.volumetric_fog = v;
        }
        if let Some(v) = reg
            .get_f32("r_expVolumetricIntensity")
            .filter(|v| v.is_finite())
        {
            cfg.volumetric_intensity = v.clamp(0.0, 2.0);
        }
        if let Some(v) = reg.get_bool("r_expLightFlicker") {
            cfg.light_flicker = v;
        }
        if let Some(v) = reg.get_bool("r_expDynamicShadows") {
            cfg.dynamic_shadows = v;
        }
        if let Some(v) = reg.get_bool("r_expMicroDetail") {
            cfg.micro_detail = v;
        }
        if let Some(v) = reg
            .get_f32("r_expMicroDetailStrength")
            .filter(|v| v.is_finite())
        {
            cfg.micro_detail_strength = v.clamp(0.0, 1.0);
        }
        if let Some(v) = reg.get_bool("r_expMultiScaleNormals") {
            cfg.multi_scale_normals = v;
        }
        if let Some(v) = reg.get_bool("r_expPom") {
            cfg.pom = v;
        }
        if let Some(v) = reg.get_bool("r_expWeatherSurfaces") {
            cfg.weather_surfaces = v;
        }
        if let Some(v) = reg.get_bool("r_expFoliage") {
            cfg.foliage = v;
        }
        if let Some(v) = reg.get_bool("r_expWaterDepth") {
            cfg.water_depth = v;
        }
        if let Some(v) = reg.get_bool("r_expUnderwaterFx") {
            cfg.underwater_fx = v;
        }
        if let Some(v) = reg.get_bool("r_expSsr") {
            cfg.ssr = v;
        }
        if let Some(v) = reg.get_str("r_expAaMode") {
            cfg.aa_mode = VisualLabAaMode::parse_cvar(v);
        }
        if let Some(v) = reg.get_f32("r_expSharpen").filter(|v| v.is_finite()) {
            cfg.sharpen = v.clamp(0.0, 1.0);
        }
        if let Some(v) = reg.get_i32("r_expPatchSubdivisions") {
            cfg.patch_subdivisions = v.clamp(0, 2) as u8;
        }
        if let Some(v) = reg.get_bool("r_expSoftParticles") {
            cfg.soft_particles = v;
        }
        if let Some(v) = reg.get_bool("r_expCombatDebris") {
            cfg.combat_debris = v;
        }
        if let Some(v) = reg.get_bool("r_expSkyAtmosphere") {
            cfg.sky_atmosphere = v;
        }
        if let Some(v) = reg.get_bool("r_expPbrSidecars") {
            cfg.pbr_sidecars = v;
        }
        cfg
    }

    /// Returns `true` when `map_name` is explicitly listed in [`Self::disabled_maps`].
    #[must_use]
    pub fn is_map_disabled(&self, map_name: Option<&str>) -> bool {
        let Some(name) = map_name else {
            return false;
        };
        let stem = canonical_map_stem(name);
        if stem.is_empty() {
            return false;
        }
        self.disabled_maps
            .split(|c: char| c == ',' || c == ';' || c.is_ascii_whitespace())
            .filter(|s| !s.is_empty())
            .any(|entry| canonical_map_stem(entry) == stem)
    }

    /// Computes the active [`EffectiveVisualLab`] state, automatically gating everything off
    /// when `r_expEnabled == 0`, when `preset == VisualPreset::Classic`, or when `map_name` is
    /// opted out via `r_expDisabledMaps`.
    #[must_use]
    pub fn effective(&self, preset: VisualPreset, map_name: Option<&str>) -> EffectiveVisualLab {
        if !self.enabled || preset == VisualPreset::Classic || self.is_map_disabled(map_name) {
            return EffectiveVisualLab::default();
        }
        EffectiveVisualLab {
            active: true,
            ibl: self.ibl,
            ibl_intensity: self.ibl_intensity,
            dir_lightgrid: self.dir_lightgrid,
            volumetric_fog: self.volumetric_fog,
            volumetric_intensity: self.volumetric_intensity,
            light_flicker: self.light_flicker,
            dynamic_shadows: self.dynamic_shadows,
            micro_detail: self.micro_detail,
            micro_detail_strength: self.micro_detail_strength,
            multi_scale_normals: self.multi_scale_normals,
            pom: self.pom,
            weather_surfaces: self.weather_surfaces,
            foliage: self.foliage,
            water_depth: self.water_depth,
            underwater_fx: self.underwater_fx,
            ssr: self.ssr,
            aa_mode: self.aa_mode,
            sharpen: self.sharpen,
            patch_subdivisions: self.patch_subdivisions,
            soft_particles: self.soft_particles,
            combat_debris: self.combat_debris,
            sky_atmosphere: self.sky_atmosphere,
            pbr_sidecars: self.pbr_sidecars,
        }
    }

    /// Counts how many individual experimental toggles/overrides are currently turned on.
    #[must_use]
    pub fn enabled_feature_count(&self) -> usize {
        usize::from(self.ibl)
            + usize::from(self.dir_lightgrid)
            + usize::from(self.volumetric_fog)
            + usize::from(self.light_flicker)
            + usize::from(self.dynamic_shadows)
            + usize::from(self.micro_detail)
            + usize::from(self.multi_scale_normals)
            + usize::from(self.pom)
            + usize::from(self.weather_surfaces)
            + usize::from(self.foliage)
            + usize::from(self.water_depth)
            + usize::from(self.underwater_fx)
            + usize::from(self.ssr)
            + usize::from(self.aa_mode != VisualLabAaMode::Inherit)
            + usize::from(self.sharpen > 0.001)
            + usize::from(self.patch_subdivisions > 0)
            + usize::from(self.soft_particles)
            + usize::from(self.combat_debris)
            + usize::from(self.sky_atmosphere)
            + usize::from(self.pbr_sidecars)
    }
}

/// Resolved per-frame experimental flags after applying master switch, Classic preset bypass,
/// and per-map opt-out (`r_expDisabledMaps`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EffectiveVisualLab {
    pub active: bool,
    pub ibl: bool,
    pub ibl_intensity: f32,
    pub dir_lightgrid: bool,
    pub volumetric_fog: bool,
    pub volumetric_intensity: f32,
    pub light_flicker: bool,
    pub dynamic_shadows: bool,
    pub micro_detail: bool,
    pub micro_detail_strength: f32,
    pub multi_scale_normals: bool,
    pub pom: bool,
    pub weather_surfaces: bool,
    pub foliage: bool,
    pub water_depth: bool,
    pub underwater_fx: bool,
    pub ssr: bool,
    pub aa_mode: VisualLabAaMode,
    pub sharpen: f32,
    pub patch_subdivisions: u8,
    pub soft_particles: bool,
    pub combat_debris: bool,
    pub sky_atmosphere: bool,
    pub pbr_sidecars: bool,
}

/// Resets every `r_exp*` cvar to its safe off-by-default value (`#187`).
pub fn reset_all_visual_lab_cvars(reg: &mut CvarRegistry) {
    for &(name, default_val) in VISUAL_LAB_CVARS {
        let _ = reg.set(name, default_val);
    }
}

/// Adds or removes `map_name` from `r_expDisabledMaps` (`#187`).
pub fn toggle_map_disabled_in_cvars(reg: &mut CvarRegistry, map_name: &str) -> bool {
    let stem = canonical_map_stem(map_name);
    if stem.is_empty() {
        return false;
    }
    let current = reg.get_str("r_expDisabledMaps").unwrap_or("");
    let mut entries: Vec<String> = current
        .split(|c: char| c == ',' || c == ';' || c.is_ascii_whitespace())
        .filter(|s| !s.is_empty())
        .map(canonical_map_stem)
        .filter(|s| !s.is_empty())
        .collect();
    entries.sort();
    entries.dedup();
    let now_disabled = if let Some(pos) = entries.iter().position(|e| e == &stem) {
        entries.remove(pos);
        false
    } else {
        entries.push(stem);
        entries.sort();
        true
    };
    let joined = entries.join(",");
    let _ = reg.set("r_expDisabledMaps", &joined);
    now_disabled
}

/// Which IBL probe source was generated for the currently loaded map (`#188`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IblProbeMode {
    #[default]
    Off,
    FarboxCubemap,
    FallbackHemisphere,
}

impl IblProbeMode {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "Off",
            Self::FarboxCubemap => "Farbox Cubemap",
            Self::FallbackHemisphere => "Fallback Hemisphere Probe",
        }
    }
}

/// Live custom-map capability & auto-bypass diagnostics displayed in the Visual Lab UI (`#187`).
#[derive(Resource, Debug, Clone, Default)]
pub struct VisualLabDiagnostics {
    pub map_name: String,
    pub has_sky_shader: bool,
    pub has_farbox: bool,
    pub has_sky_portal: bool,
    pub has_sun: bool,
    pub has_fog: bool,
    pub has_water_fog: bool,
    pub has_lightgrid: bool,
    pub weather_kind: WeatherKind,
    pub sky_ceiling_valid: bool,
    pub patch_count: usize,
    pub patch_subdivisions_used: usize,
    pub ibl_mode: IblProbeMode,
    pub volumetric_active: bool,
    pub volumetric_note: String,
    pub ssr_note: String,
    pub weather_note: String,
    pub sky_atmosphere_note: String,
    pub sidecar_dir: String,
    pub sidecar_hits: usize,
    pub smoothed_fps: f32,
    pub frame_time_ms: f32,
}

/// Runtime GPU textures and metadata owned by Visual Lab across the active map.
#[derive(Resource, Debug, Clone)]
pub struct VisualLabRuntimeAssets {
    /// Synthesized sky cubemap for `GeneratedEnvironmentMapLight` (`#188`).
    pub ibl_cubemap: Option<Handle<Image>>,
    /// Which probe mode produced [`Self::ibl_cubemap`].
    pub ibl_mode: IblProbeMode,
    /// Map-matched sky reflection tint (linear RGB) for water Fresnel (`#188`).
    pub sky_reflect_tint: Vec3,
    /// Map-matched horizon haze tint (linear RGB) for sky atmosphere blending (`#201`).
    pub sky_horizon_tint: Vec3,
    /// Whether the loaded map defines an explicit `q3map_sun` / `q3map_sunExt`.
    pub has_sun: bool,
    /// Normalized direction toward the sun in Bevy Y-up space.
    pub sun_dir_bevy: Vec3,
    /// Normalized direction toward the sun in ET Z-up space.
    pub sun_dir_et: Vec3,
    /// Sun colour (linear RGB).
    pub sun_color_linear: Vec3,
    /// Uploaded `SkyCeilingMap` `Rgba16Float` texture (`#194`).
    pub ceiling_texture: Option<Handle<Image>>,
    /// `(origin_x, origin_z, inv_world_width, inv_world_depth)` for `ceiling_texture`.
    pub ceiling_bounds: Vec4,
    /// Whether `ceiling_texture` contains valid shelter heights for the loaded map.
    pub ceiling_valid: bool,
    /// Fallback 1x1 white height texture (`r = 0.5`) so POM/ceiling bindings stay valid.
    pub neutral_fallback: Option<Handle<Image>>,
    /// Active volumetric `FogVolume` entity (`#190`).
    pub volumetric_volume: Option<Entity>,
    /// Local cosmetic PBR sidecar root directory (`<homepath>/etgold_pbr`, `#202`).
    pub sidecar_dir: Option<PathBuf>,
    /// Count of cosmetic PBR sidecar textures resolved on the current map (`#202`).
    pub sidecar_hits: usize,
    /// Map world bounds in Bevy space (used to size `FogVolume`).
    pub world_center_bevy: Vec3,
    pub world_extents_bevy: Vec3,
}

impl Default for VisualLabRuntimeAssets {
    fn default() -> Self {
        Self {
            ibl_cubemap: None,
            ibl_mode: IblProbeMode::Off,
            sky_reflect_tint: Vec3::new(0.55, 0.72, 0.88),
            sky_horizon_tint: Vec3::new(0.55, 0.65, 0.78),
            has_sun: false,
            sun_dir_bevy: Vec3::new(0.4, 0.85, 0.35).normalize(),
            sun_dir_et: Vec3::new(0.45, 0.35, 0.82).normalize(),
            sun_color_linear: Vec3::ONE,
            ceiling_texture: None,
            ceiling_bounds: Vec4::ZERO,
            ceiling_valid: false,
            neutral_fallback: None,
            volumetric_volume: None,
            sidecar_dir: None,
            sidecar_hits: 0,
            world_center_bevy: Vec3::ZERO,
            world_extents_bevy: Vec3::splat(4096.0),
        }
    }
}

/// Startup system registering all Visual Lab `r_exp*` archive cvars (all Off by default).
pub fn register_visual_lab_cvars_system(cvars: Option<ResMut<CvarStore>>) {
    let Some(mut cvars) = cvars else {
        return;
    };
    for &(name, default_val) in VISUAL_LAB_CVARS {
        let _ = cvars.0.register(name, default_val, CvarFlags::ARCHIVE);
    }
}

/// Live-sync system mirroring all `r_exp*` cvars into [`VisualLabConfig`] and tracking
/// `fs_homepath` for the local cosmetic PBR sidecar directory (`#187`, `#202`).
pub fn sync_visual_lab_cvars_system(
    cvars: Option<Res<CvarStore>>,
    mut config: ResMut<VisualLabConfig>,
    mut runtime: ResMut<VisualLabRuntimeAssets>,
    mut last_gen: Local<Option<u64>>,
) {
    let Some(cvars) = cvars else {
        return;
    };
    let cvar_gen = cvars.0.generation();
    if *last_gen == Some(cvar_gen) {
        return;
    }
    *last_gen = Some(cvar_gen);

    let next = VisualLabConfig::from_registry(&cvars.0);
    if *config != next {
        *config = next;
    }

    let sidecar_dir = cvars
        .0
        .get_str("fs_homepath")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|home| PathBuf::from(home).join(PBR_SIDECAR_SUBDIR));
    if runtime.sidecar_dir != sidecar_dir {
        runtime.sidecar_dir = sidecar_dir;
    }
}

// -------------------------------------------------------------------------------------------------
// #199 — Adaptive Bezier Patch Tessellation
// -------------------------------------------------------------------------------------------------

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

// -------------------------------------------------------------------------------------------------
// #202 — Local Client-Side Cosmetic PBR Sidecar Loader
// -------------------------------------------------------------------------------------------------

/// Resolves an optional user-installed cosmetic PBR sidecar texture (`_n`, `_r`, `_m`, `_h`)
/// from `<homepath>/etgold_pbr/` outside the `sv_pure 1` VFS `.pk3` manifest.
///
/// Rejects any non-cosmetic suffix, absolute paths, or `..` traversal components.
#[must_use]
pub fn resolve_cosmetic_sidecar_image(
    sidecar_root: &Path,
    texture_path: &str,
    suffix: &str,
) -> Option<RgbaImage> {
    if !ALLOWED_PBR_SIDECAR_SUFFIXES.contains(&suffix) {
        return None;
    }
    let normalized = normalize_shader_name(texture_path);
    if normalized.is_empty()
        || normalized.starts_with('/')
        || normalized.contains("..")
        || normalized.contains(':')
    {
        return None;
    }

    const EXTS: [&str; 4] = ["png", "tga", "jpg", "dds"];
    for ext in EXTS {
        let rel = format!("{normalized}{suffix}.{ext}");
        let full = sidecar_root.join(&rel);
        let Ok(bytes) = std::fs::read(&full) else {
            continue;
        };
        if let Some(fmt) = ImageFormat::from_extension(ext)
            && let Ok(img) = image::load_from_memory_with_format(&bytes, fmt)
        {
            return Some(img.to_rgba8());
        }
        if let Ok(img) = image::load_from_memory(&bytes) {
            return Some(img.to_rgba8());
        }
    }
    None
}

// -------------------------------------------------------------------------------------------------
// #188 — Runtime Sky-Derived IBL Cubemap Synthesis
// -------------------------------------------------------------------------------------------------

/// Power-of-two edge size for runtime sky IBL cubemaps (fast CPU build + GPU prefiltering).
const IBL_CUBEMAP_FACE_SIZE: u32 = 32;

fn srgb_u8_to_linear(v: u8) -> f32 {
    let x = f32::from(v) / 255.0;
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb_u8(v: f32) -> u8 {
    let x = v.clamp(0.0, 1.0);
    let s = if x <= 0.0031308 {
        x * 12.92
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Evaluates the direction vector in Bevy Y-up space for cubemap `layer` (`0..6`:
/// `+X, -X, +Y, -Y, +Z, -Z`) and face UV `(u, v)` in `[-1, 1]`.
#[inline]
fn cubemap_layer_dir_bevy(layer: usize, u: f32, v: f32) -> Vec3 {
    let raw = match layer {
        0 => Vec3::new(1.0, -v, -u),  // +X
        1 => Vec3::new(-1.0, -v, u),  // -X
        2 => Vec3::new(u, 1.0, v),    // +Y
        3 => Vec3::new(u, -1.0, -v),  // -Y
        4 => Vec3::new(u, -v, 1.0),   // +Z
        _ => Vec3::new(-u, -v, -1.0), // -Z
    };
    raw.normalize_or_zero()
}

/// Samples the 6-face ET Z-up farbox array (in `SKYBOX_SUFFIXES` order:
/// `rt, bk, lf, ft, up, dn`) for a direction vector in ET Z-up space.
fn sample_et_farbox(faces: &[Option<RgbaImage>; 6], dir_et: Vec3) -> Vec3 {
    let d = dir_et.normalize_or_zero();
    let a = d.abs();
    let (side, s, t) = if a.x >= a.y && a.x >= a.z {
        if d.x > 0.0 {
            (0usize, -d.y / a.x, d.z / a.x)
        } else {
            (1usize, d.y / a.x, d.z / a.x)
        }
    } else if a.y >= a.z {
        if d.y > 0.0 {
            (2usize, d.x / a.y, d.z / a.y)
        } else {
            (3usize, -d.x / a.y, d.z / a.y)
        }
    } else if d.z < 0.0 {
        (5usize, -d.y / a.z, d.x / a.z)
    } else {
        (4usize, -d.y / a.z, -d.x / a.z)
    };
    // Match `q3_sky.wgsl::sky_farbox_uv` (`sky_texorder`: swap sides 1 and 2).
    let image_idx = match side {
        1 => 2,
        2 => 1,
        other => other,
    };
    let Some(img) = faces.get(image_idx).and_then(Option::as_ref) else {
        return Vec3::splat(0.18);
    };
    let u = ((s + 1.0) * 0.5).clamp(0.0, 1.0);
    let v = (1.0 - (t + 1.0) * 0.5).clamp(0.0, 1.0);
    let px = ((u * (img.width().saturating_sub(1)) as f32).round() as u32)
        .min(img.width().saturating_sub(1));
    let py = ((v * (img.height().saturating_sub(1)) as f32).round() as u32)
        .min(img.height().saturating_sub(1));
    let p = img.get_pixel(px, py);
    Vec3::new(
        srgb_u8_to_linear(p[0]),
        srgb_u8_to_linear(p[1]),
        srgb_u8_to_linear(p[2]),
    )
}

fn finalize_cubemap_image(data: Vec<u8>, size: u32, label: &str) -> Image {
    let mut image = Image::new(
        Extent3d {
            width: size,
            height: size,
            depth_or_array_layers: 6,
        },
        TextureDimension::D2,
        data,
        TextureFormat::Rgba8UnormSrgb,
        RenderAssetUsages::default(),
    );
    image.texture_view_descriptor = Some(TextureViewDescriptor {
        dimension: Some(TextureViewDimension::Cube),
        ..default()
    });
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some(label.to_owned()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Linear,
        ..default()
    });
    image
}

/// Builds a 6-layer Bevy Y-up cubemap [`Image`] from an ET `skyParms` farbox, returning
/// `(cubemap_image, avg_upper_sky_linear, avg_horizon_linear)`.
#[must_use]
pub fn build_sky_ibl_cubemap_from_farbox(
    faces: &[Option<RgbaImage>; 6],
    sun_dir_bevy: Option<Vec3>,
    sun_color_linear: Vec3,
) -> Option<(Image, Vec3, Vec3)> {
    if faces.iter().all(Option::is_none) {
        return None;
    }
    let size = IBL_CUBEMAP_FACE_SIZE;
    let mut bytes = Vec::with_capacity((size * size * 6 * 4) as usize);
    let mut upper_sum = Vec3::ZERO;
    let mut upper_count = 0.0_f32;
    let mut horizon_sum = Vec3::ZERO;
    let mut horizon_count = 0.0_f32;

    for layer in 0..6 {
        for y in 0..size {
            let v = ((y as f32 + 0.5) / size as f32) * 2.0 - 1.0;
            for x in 0..size {
                let u = ((x as f32 + 0.5) / size as f32) * 2.0 - 1.0;
                let dir_bevy = cubemap_layer_dir_bevy(layer, u, v);
                let dir_et = Vec3::new(dir_bevy.x, -dir_bevy.z, dir_bevy.y);
                let mut col = sample_et_farbox(faces, dir_et);
                if let Some(sun) = sun_dir_bevy {
                    let lobe = dir_bevy.dot(sun).max(0.0).powf(48.0);
                    col += sun_color_linear * lobe * 0.65;
                }
                if dir_bevy.y > 0.15 {
                    upper_sum += col;
                    upper_count += 1.0;
                }
                if dir_bevy.y.abs() <= 0.2 {
                    horizon_sum += col;
                    horizon_count += 1.0;
                }
                bytes.extend_from_slice(&[
                    linear_to_srgb_u8(col.x),
                    linear_to_srgb_u8(col.y),
                    linear_to_srgb_u8(col.z),
                    255,
                ]);
            }
        }
    }

    let sky_tint = if upper_count > 0.0 {
        (upper_sum / upper_count).clamp(Vec3::splat(0.04), Vec3::ONE)
    } else {
        Vec3::new(0.45, 0.55, 0.68)
    };
    let horizon_tint = if horizon_count > 0.0 {
        (horizon_sum / horizon_count).clamp(Vec3::splat(0.04), Vec3::ONE)
    } else {
        sky_tint
    };
    Some((
        finalize_cubemap_image(bytes, size, "etgold_sky_ibl_farbox"),
        sky_tint,
        horizon_tint,
    ))
}

/// Builds a conservative fallback hemisphere cubemap for custom maps that lack a 6-face farbox
/// (indoor-only maps, cloud-only skies, or `CS_SKYBOXORG` sky portals).
#[must_use]
pub fn build_fallback_hemisphere_cubemap(
    zenith_linear: Vec3,
    horizon_linear: Vec3,
    ground_linear: Vec3,
    sun_dir_bevy: Option<Vec3>,
    sun_color_linear: Vec3,
) -> (Image, Vec3) {
    let size = IBL_CUBEMAP_FACE_SIZE;
    let mut bytes = Vec::with_capacity((size * size * 6 * 4) as usize);

    for layer in 0..6 {
        for y in 0..size {
            let v = ((y as f32 + 0.5) / size as f32) * 2.0 - 1.0;
            for x in 0..size {
                let u = ((x as f32 + 0.5) / size as f32) * 2.0 - 1.0;
                let dir = cubemap_layer_dir_bevy(layer, u, v);
                let mut col = if dir.y >= 0.0 {
                    horizon_linear.lerp(zenith_linear, dir.y.powf(0.65))
                } else {
                    horizon_linear.lerp(ground_linear, (-dir.y).powf(0.5))
                };
                if let Some(sun) = sun_dir_bevy {
                    let lobe = dir.dot(sun).max(0.0).powf(32.0);
                    col += sun_color_linear * lobe * 0.45;
                }
                bytes.extend_from_slice(&[
                    linear_to_srgb_u8(col.x),
                    linear_to_srgb_u8(col.y),
                    linear_to_srgb_u8(col.z),
                    255,
                ]);
            }
        }
    }

    let sky_tint = horizon_linear
        .lerp(zenith_linear, 0.5)
        .clamp(Vec3::splat(0.04), Vec3::ONE);
    (
        finalize_cubemap_image(bytes, size, "etgold_sky_ibl_fallback"),
        sky_tint,
    )
}

/// Encodes a [`SkyCeilingMap`] into a universally filterable `Rgba16Float` GPU texture (`#194`):
/// `R = ceiling_y` (Bevy Y-up), `G = 1.0` when valid (`0.0` when open sky / unknown).
#[must_use]
pub fn build_sky_ceiling_gpu_texture(ceiling: &SkyCeilingMap) -> Option<(Image, Vec4)> {
    let (width, depth, origin_x, origin_z, cell_size, heights) = ceiling.raw_grid()?;
    if width == 0 || depth == 0 || heights.len() != width * depth {
        return None;
    }
    let any_valid = heights.iter().any(|h| h.is_finite());
    if !any_valid {
        return None;
    }

    let mut bytes = Vec::with_capacity(width * depth * 8);
    let zero_f16 = f32_to_f16_bits(0.0).to_le_bytes();
    let one_f16 = f32_to_f16_bits(1.0).to_le_bytes();
    for &h in heights {
        if h.is_finite() {
            bytes.extend_from_slice(&f32_to_f16_bits(h.clamp(-60_000.0, 60_000.0)).to_le_bytes());
            bytes.extend_from_slice(&one_f16);
        } else {
            bytes.extend_from_slice(&zero_f16);
            bytes.extend_from_slice(&zero_f16);
        }
        bytes.extend_from_slice(&zero_f16);
        bytes.extend_from_slice(&one_f16);
    }

    let mut image = Image::new(
        Extent3d {
            width: width as u32,
            height: depth as u32,
            depth_or_array_layers: 1,
        },
        TextureDimension::D2,
        bytes,
        TextureFormat::Rgba16Float,
        RenderAssetUsages::default(),
    );
    image.sampler = ImageSampler::Descriptor(ImageSamplerDescriptor {
        label: Some("etgold_sky_ceiling_map".to_owned()),
        address_mode_u: ImageAddressMode::ClampToEdge,
        address_mode_v: ImageAddressMode::ClampToEdge,
        address_mode_w: ImageAddressMode::ClampToEdge,
        mag_filter: ImageFilterMode::Linear,
        min_filter: ImageFilterMode::Linear,
        mipmap_filter: ImageFilterMode::Nearest,
        ..default()
    });

    let world_w = (width as f32 * cell_size).max(1.0);
    let world_d = (depth as f32 * cell_size).max(1.0);
    let bounds = Vec4::new(origin_x, origin_z, 1.0 / world_w, 1.0 / world_d);
    Some((image, bounds))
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

/// Estimates an average linear ambient tint from a map's BSP lightgrid (used to keep fallback IBL
/// dark and realistic on indoor/night custom maps).
fn average_lightgrid_linear(bsp: &BspMap) -> Option<Vec3> {
    if bsp.light_grid.cells.is_empty() {
        return None;
    }
    let step = (bsp.light_grid.cells.len() / 256).max(1);
    let mut sum = Vec3::ZERO;
    let mut count = 0.0_f32;
    for cell in bsp.light_grid.cells.iter().step_by(step) {
        let amb = Vec3::new(
            srgb_u8_to_linear(cell.ambient[0]),
            srgb_u8_to_linear(cell.ambient[1]),
            srgb_u8_to_linear(cell.ambient[2]),
        );
        let dir = Vec3::new(
            srgb_u8_to_linear(cell.directed[0]),
            srgb_u8_to_linear(cell.directed[1]),
            srgb_u8_to_linear(cell.directed[2]),
        );
        sum += amb + dir * 0.35;
        count += 1.0;
    }
    (count > 0.0).then(|| (sum / count).clamp(Vec3::splat(0.03), Vec3::ONE))
}

/// Refreshes Visual Lab map-derived GPU resources (sky IBL cubemap, `SkyCeilingMap` GPU texture,
/// sun/horizon hints, and custom-map diagnostics) whenever a new BSP or weather ceiling loads.
#[allow(clippy::too_many_arguments)]
pub fn refresh_visual_lab_map_assets_system(
    loaded_map: Res<LoadedMapAssets>,
    vfs_res: Option<Res<MapVfsResource>>,
    fog_state: Res<GlobalFogState>,
    portal_state: Res<SkyPortalState>,
    weather: Option<Res<WeatherConfig>>,
    ceiling: Option<Res<SkyCeilingMap>>,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    mut images: ResMut<Assets<Image>>,
    mut runtime: ResMut<VisualLabRuntimeAssets>,
    mut diag: ResMut<VisualLabDiagnostics>,
    mut last_bsp: Local<Option<usize>>,
    mut last_ceiling_dims: Local<(usize, usize)>,
) {
    let _ = ensure_neutral_fallback_image(&mut runtime, &mut images);

    let ceiling_dims = ceiling.as_ref().map_or((0, 0), |c| c.dimensions());
    let bsp_ptr = loaded_map.bsp.as_ref().map(|b| Arc::as_ptr(b) as usize);
    let bsp_changed = bsp_ptr != *last_bsp;
    let ceiling_changed = ceiling_dims != *last_ceiling_dims;

    if ceiling_changed {
        *last_ceiling_dims = ceiling_dims;
        if let Some(c) = ceiling.as_deref()
            && let Some((img, bounds)) = build_sky_ceiling_gpu_texture(c)
        {
            runtime.ceiling_texture = Some(images.add(img));
            runtime.ceiling_bounds = bounds;
            runtime.ceiling_valid = true;
        } else {
            runtime.ceiling_texture = None;
            runtime.ceiling_bounds = Vec4::ZERO;
            runtime.ceiling_valid = false;
        }
    }

    if !bsp_changed {
        return;
    }
    *last_bsp = bsp_ptr;

    let Some(bsp) = loaded_map.bsp.as_ref() else {
        runtime.ibl_cubemap = None;
        runtime.ibl_mode = IblProbeMode::Off;
        runtime.has_sun = false;
        *diag = VisualLabDiagnostics::default();
        return;
    };

    let map_name = loaded_map
        .map_name
        .as_deref()
        .map(canonical_map_stem)
        .unwrap_or_default();

    // Compute world bounds in Bevy Y-up space for volumetric FogVolume sizing.
    if let Some(ws) = bsp.worldspawn_model() {
        let min_b = super::coords::et_to_bevy_pos(ws.mins);
        let max_b = super::coords::et_to_bevy_pos(ws.maxs);
        let lo = min_b.min(max_b);
        let hi = min_b.max(max_b);
        runtime.world_center_bevy = (lo + hi) * 0.5;
        runtime.world_extents_bevy = (hi - lo).max(Vec3::splat(512.0));
    }

    let sky_def = vfs_res
        .as_ref()
        .and_then(|res| select_sky_shader(bsp, &res.shaders));
    let sun_def = vfs_res
        .as_ref()
        .and_then(|res| find_map_sun_light(bsp, &res.shaders));

    let (has_sun, sun_dir_et, sun_dir_bevy, sun_color_linear) = if let Some(sun) = sun_def {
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
            Vec3::new(dir_et.x, dir_et.y, dir_et.z),
            dir_bevy,
            Vec3::new(lin.red, lin.green, lin.blue),
        )
    } else {
        (
            false,
            Vec3::new(0.45, 0.35, 0.82).normalize(),
            Vec3::new(0.4, 0.85, 0.35).normalize(),
            Vec3::new(0.95, 0.92, 0.85),
        )
    };
    runtime.has_sun = has_sun;
    runtime.sun_dir_et = sun_dir_et;
    runtime.sun_dir_bevy = sun_dir_bevy;
    runtime.sun_color_linear = sun_color_linear;

    // Synthesize IBL cubemap from skyParms farbox if present, else conservative fallback hemisphere.
    let farbox_result = vfs_res.as_ref().and_then(|res| {
        let base = sky_def.as_ref()?.sky_parms.as_ref()?.farbox.as_deref()?;
        let paths = skybox_face_paths(base);
        let faces: [Option<RgbaImage>; 6] =
            std::array::from_fn(|i| decode_rgba_from_vfs(&res.vfs, &paths[i]));
        build_sky_ibl_cubemap_from_farbox(&faces, has_sun.then_some(sun_dir_bevy), sun_color_linear)
    });

    if let Some((cubemap, sky_tint, horizon_tint)) = farbox_result {
        runtime.ibl_cubemap = Some(images.add(cubemap));
        runtime.ibl_mode = IblProbeMode::FarboxCubemap;
        runtime.sky_reflect_tint = sky_tint;
        runtime.sky_horizon_tint = horizon_tint;
    } else {
        // Fallback hemisphere probe calibrated to fog / lightgrid so night & indoor maps stay dark.
        let lg_avg = average_lightgrid_linear(bsp).unwrap_or(Vec3::splat(0.18));
        let fog_col = fog_state
            .map
            .map(|f| {
                let l = Color::srgb(f.color.x, f.color.y, f.color.z).to_linear();
                Vec3::new(l.red, l.green, l.blue)
            })
            .or_else(|| {
                sky_def.as_ref().and_then(|d| d.sky_fog).map(|sf| {
                    let l = Color::srgb(sf.color.x, sf.color.y, sf.color.z).to_linear();
                    Vec3::new(l.red, l.green, l.blue)
                })
            });
        let horizon = fog_col.unwrap_or_else(|| lg_avg * 0.9);
        let zenith = if has_sun {
            (horizon * 0.7 + sun_color_linear * 0.25).clamp(Vec3::splat(0.04), Vec3::ONE)
        } else {
            (horizon * 0.85).clamp(Vec3::splat(0.03), Vec3::splat(0.6))
        };
        let ground = (lg_avg * 0.45).clamp(Vec3::splat(0.02), Vec3::splat(0.35));
        let (cubemap, sky_tint) = build_fallback_hemisphere_cubemap(
            zenith,
            horizon,
            ground,
            has_sun.then_some(sun_dir_bevy),
            sun_color_linear,
        );
        runtime.ibl_cubemap = Some(images.add(cubemap));
        runtime.ibl_mode = IblProbeMode::FallbackHemisphere;
        runtime.sky_reflect_tint = sky_tint;
        runtime.sky_horizon_tint = horizon;
    }

    let patch_count = bsp
        .faces
        .iter()
        .filter(|f| f.face_type == FaceType::Patch)
        .count();
    let eff = config.effective(settings.preset, Some(&map_name));
    let patch_subdivisions_used = adaptive_patch_subdivisions(bsp, eff.patch_subdivisions);

    diag.map_name = map_name;
    diag.has_sky_shader = sky_def.is_some();
    diag.has_farbox = runtime.ibl_mode == IblProbeMode::FarboxCubemap;
    diag.has_sky_portal = portal_state.effective().is_some();
    diag.has_sun = has_sun;
    diag.has_fog = fog_state.map.is_some();
    diag.has_water_fog = fog_state.water.is_some();
    diag.has_lightgrid = !bsp.light_grid.is_empty();
    diag.weather_kind = weather.as_ref().map_or(WeatherKind::None, |w| w.kind);
    diag.sky_ceiling_valid = runtime.ceiling_valid;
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

// -------------------------------------------------------------------------------------------------
// #188, #190, #191, #196, #197, #198 — Camera, Volumetric Fog, IBL, SSR, AA, CAS & Dynamic Lights
// -------------------------------------------------------------------------------------------------

/// Marker for the Visual Lab volumetric fog volume entity (`#190`).
#[derive(Component, Debug, Clone, Copy)]
pub struct VisualLabFogVolume;

/// Applies Visual Lab camera components (`GeneratedEnvironmentMapLight`, `VolumetricFog`,
/// `ScreenSpaceReflections`, `Smaa`, `TemporalAntiAliasing`, `ContrastAdaptiveSharpening`,
/// `DepthPrepass`) and directional `VolumetricLight` + `FogVolume` live without restart.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn apply_visual_lab_camera_system(
    mut commands: Commands,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    fog_state: Res<GlobalFogState>,
    mut runtime: ResMut<VisualLabRuntimeAssets>,
    mut diag: ResMut<VisualLabDiagnostics>,
    cameras: Query<
        (Entity, Ref<Camera3d>),
        (
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    sun_lights: Query<(Entity, &DirectionalLight), With<MapSunLight>>,
    mut last_applied: Local<
        Option<(
            EffectiveVisualLab,
            VisualPreset,
            bool,
            Option<AssetId<Image>>,
        )>,
    >,
) {
    let eff = config.effective(settings.preset, loaded_map.map_name.as_deref());
    let profile = settings.profile();
    let ibl_id = runtime.ibl_cubemap.as_ref().map(Handle::id);
    let state_key = (eff, settings.preset, runtime.has_sun, ibl_id);
    let has_new_camera = cameras.iter().any(|(_, cam)| cam.is_added());
    let needs_apply = *last_applied != Some(state_key)
        || has_new_camera
        || settings.is_changed()
        || fog_state.is_changed();
    if !needs_apply {
        return;
    }
    *last_applied = Some(state_key);

    // Check volumetric eligibility: requires directional CSM shadows + map sun (#190).
    let volumetric_eligible = eff.volumetric_fog && profile.directional_shadows && runtime.has_sun;
    diag.volumetric_active = volumetric_eligible;
    diag.volumetric_note = if !eff.volumetric_fog {
        String::new()
    } else if !runtime.has_sun {
        "Auto-bypassed: map has no q3map_sun".to_owned()
    } else if !profile.directional_shadows {
        "Auto-bypassed: dynamic sun shadows are Off".to_owned()
    } else {
        "Active (sun shafts)".to_owned()
    };

    // Check SSR/TAA MSAA compatibility note (#197, #198).
    let force_msaa_off = profile.ssao_quality.is_some()
        || eff.ssr
        || eff.aa_mode == VisualLabAaMode::Taa
        || eff.aa_mode == VisualLabAaMode::Smaa;
    diag.ssr_note = if eff.ssr && profile.msaa != Msaa::Off {
        "Active (switched MSAA -> post-process AA)".to_owned()
    } else if eff.ssr {
        "Active".to_owned()
    } else {
        String::new()
    };
    diag.ibl_mode = if eff.ibl && runtime.ibl_cubemap.is_some() {
        runtime.ibl_mode
    } else {
        IblProbeMode::Off
    };

    // Synchronize VolumetricLight on MapSunLight & world-sized FogVolume (#190).
    for (sun_entity, _) in &sun_lights {
        let mut ec = commands.entity(sun_entity);
        if volumetric_eligible {
            ec.insert(VolumetricLight);
        } else {
            ec.remove::<VolumetricLight>();
        }
    }
    if volumetric_eligible {
        // Clamp scattering density against dense map fog so foggy custom maps never wash out.
        let fog_attenuation = match fog_state.effective().map(|f| f.mode) {
            Some(super::fog::FogMode::Linear { end, .. }) if end < 2000.0 => 0.45,
            Some(super::fog::FogMode::Exponential { density }) if density > 0.001 => 0.45,
            _ => 1.0,
        };
        let density = (0.0025 * eff.volumetric_intensity * fog_attenuation).clamp(0.0002, 0.01);
        let fog_color = Color::LinearRgba(LinearRgba::rgb(
            runtime.sun_color_linear.x,
            runtime.sun_color_linear.y,
            runtime.sun_color_linear.z,
        ));
        let volume = FogVolume {
            fog_color,
            density_factor: density,
            ..default()
        };
        let tf = Transform::from_translation(runtime.world_center_bevy)
            .with_scale(runtime.world_extents_bevy);
        if let Some(existing) = runtime.volumetric_volume {
            commands.entity(existing).insert((volume, tf));
        } else {
            let ent = commands
                .spawn((
                    Name::new("VisualLabFogVolume"),
                    MapEntity,
                    VisualLabFogVolume,
                    volume,
                    tf,
                ))
                .id();
            runtime.volumetric_volume = Some(ent);
        }
    } else if let Some(existing) = runtime.volumetric_volume.take() {
        commands.entity(existing).try_despawn();
    }

    // Apply per-camera Visual Lab components cleanly.
    for (cam_entity, _) in &cameras {
        let mut ec = commands.entity(cam_entity);

        // #188 Sky-derived IBL
        if eff.ibl
            && let Some(cubemap) = runtime.ibl_cubemap.clone()
        {
            // Calibrated for Quake-unit exposure (~300–1200 cd/m^2).
            let intensity = (eff.ibl_intensity * 650.0).clamp(0.0, 2000.0);
            ec.insert(GeneratedEnvironmentMapLight {
                environment_map: cubemap,
                intensity,
                rotation: Quat::IDENTITY,
                affects_lightmapped_mesh_diffuse: false,
            });
        } else {
            ec.remove::<GeneratedEnvironmentMapLight>();
        }

        // #190 VolumetricFog on camera
        if volumetric_eligible {
            ec.insert((
                Hdr,
                VolumetricFog {
                    ambient_color: Color::LinearRgba(LinearRgba::rgb(
                        runtime.sky_reflect_tint.x,
                        runtime.sky_reflect_tint.y,
                        runtime.sky_reflect_tint.z,
                    )),
                    ambient_intensity: 0.02 * eff.volumetric_intensity,
                    jitter: if eff.aa_mode == VisualLabAaMode::Taa {
                        0.5
                    } else {
                        0.0
                    },
                    step_count: 32,
                },
            ));
        } else {
            ec.remove::<VolumetricFog>();
        }

        // #197 ScreenSpaceReflections (strict roughness threshold so matte custom floors stay matte)
        if eff.ssr {
            ec.insert((
                Hdr,
                ScreenSpaceReflections {
                    min_perceptual_roughness: 0.02..0.06,
                    max_perceptual_roughness: 0.28..0.44,
                    thickness: 10.0,
                    linear_steps: 24,
                    linear_march_exponent: 1.5,
                    edge_fadeout: 0.04..0.12,
                    bisection_steps: 4,
                    use_secant: true,
                },
            ));
        } else {
            ec.remove::<ScreenSpaceReflections>();
        }

        // #196 / #200 DepthPrepass when depth-aware water or soft depth particles are enabled
        if eff.water_depth || eff.soft_particles {
            ec.insert(DepthPrepass);
        } else if !eff.ssr && eff.aa_mode != VisualLabAaMode::Taa && profile.ssao_quality.is_none()
        {
            ec.remove::<DepthPrepass>();
        }

        // #198 SMAA / TAA override & MSAA coordination
        if force_msaa_off {
            ec.insert(Msaa::Off);
        } else {
            ec.insert(profile.msaa);
        }
        match eff.aa_mode {
            VisualLabAaMode::Smaa => {
                ec.insert(Smaa {
                    preset: SmaaPreset::High,
                });
                ec.remove::<Fxaa>();
                ec.remove::<TemporalAntiAliasing>();
            }
            VisualLabAaMode::Taa => {
                ec.insert(TemporalAntiAliasing::default());
                ec.remove::<Fxaa>();
                ec.remove::<Smaa>();
            }
            VisualLabAaMode::Inherit => {
                ec.remove::<Smaa>();
                ec.remove::<TemporalAntiAliasing>();
                if profile.fxaa_enabled || (eff.ssr && profile.msaa != Msaa::Off) {
                    ec.insert(Fxaa::default());
                } else {
                    ec.remove::<Fxaa>();
                }
            }
        }

        // #198 Contrast Adaptive Sharpening (CAS)
        if eff.sharpen > 0.001 {
            ec.insert(ContrastAdaptiveSharpening {
                enabled: true,
                sharpening_strength: eff.sharpen.clamp(0.0, 1.0),
                denoise: false,
            });
        } else {
            ec.remove::<ContrastAdaptiveSharpening>();
        }
    }
}

/// Applies organic flame flicker to fire/torch `MapPointLight`s (`#191`) and enforces a strict
/// shadow-caster budget (`<= MAX_DYNAMIC_SHADOW_LIGHTS`) across nearby fire and combat lights.
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_visual_lab_lights_system(
    time: Res<Time>,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    combat_pool: Option<Res<CombatLightPool>>,
    cameras: Query<
        &GlobalTransform,
        (
            With<Camera3d>,
            Without<SkyPortalCamera>,
            Without<crate::render::multiview::MultiviewCamera>,
        ),
    >,
    mut map_lights: Query<(Entity, &MapPointLight, &GlobalTransform, &mut PointLight)>,
    mut combat_lights: Query<&mut PointLight, Without<MapPointLight>>,
    mut was_flicker: Local<bool>,
    mut was_shadows: Local<bool>,
) {
    let eff = config.effective(settings.preset, loaded_map.map_name.as_deref());
    let profile = settings.profile();
    let allow_shadows = eff.dynamic_shadows && profile.directional_shadows;

    // 1. Flame/torch organic flicker (#191)
    if eff.light_flicker {
        let t = time.elapsed_secs();
        for (_, meta, _, mut light) in &mut map_lights {
            if !meta.is_fire {
                continue;
            }
            let p = meta.flicker_phase;
            let wave = 1.0
                + 0.09 * (t * 7.3 + p).sin()
                + 0.05 * (t * 13.7 + p * 1.7).sin()
                + 0.03 * (t * 23.1 + p * 0.6).cos();
            let scale = wave.clamp(0.82, 1.18);
            light.intensity = meta.base_intensity * scale;
            let base = meta.base_color.to_srgba();
            let warm_shift = ((scale - 1.0) * 0.18).clamp(-0.04, 0.04);
            light.color = Color::srgb(
                (base.red + warm_shift).clamp(0.0, 1.0),
                (base.green + warm_shift * 0.5).clamp(0.0, 1.0),
                base.blue,
            );
        }
        *was_flicker = true;
    } else if *was_flicker {
        for (_, meta, _, mut light) in &mut map_lights {
            if meta.is_fire {
                light.intensity = meta.base_intensity;
                light.color = meta.base_color;
            }
        }
        *was_flicker = false;
    }

    // 2. Budgeted dynamic point-light shadow casters (hard cap MAX_DYNAMIC_SHADOW_LIGHTS, #191)
    if allow_shadows {
        let viewer_pos = cameras
            .iter()
            .next()
            .map_or(Vec3::ZERO, GlobalTransform::translation);

        // Candidate tuple: (score, is_combat, entity)
        let mut candidates: Vec<(f32, bool, Entity)> = Vec::new();
        if let Some(pool) = combat_pool.as_deref() {
            for active in pool.active_lights() {
                if let Some(ent) = active.entity {
                    let score = active.priority_score(viewer_pos) * 1.5;
                    candidates.push((score, true, ent));
                }
            }
        }
        for (ent, meta, tf, light) in &map_lights {
            if !meta.is_fire || meta.budget_rank >= profile.max_point_lights {
                continue;
            }
            let dist_sq = tf.translation().distance_squared(viewer_pos);
            let range_sq = (light.range * light.range).max(1.0);
            if dist_sq > range_sq * 2.5 {
                continue;
            }
            let score = light.intensity / (1.0 + dist_sq / range_sq);
            candidates.push((score, false, ent));
        }

        candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
        candidates.truncate(MAX_DYNAMIC_SHADOW_LIGHTS);

        for (ent, _, _, mut light) in &mut map_lights {
            let want = candidates.iter().any(|&(_, is_c, e)| !is_c && e == ent);
            if light.shadow_maps_enabled != want {
                light.shadow_maps_enabled = want;
            }
        }
        if let Some(pool) = combat_pool.as_deref() {
            for active in pool.active_lights() {
                if let Some(ent) = active.entity
                    && let Ok(mut light) = combat_lights.get_mut(ent)
                {
                    let want = candidates.iter().any(|&(_, is_c, e)| is_c && e == ent);
                    if light.shadow_maps_enabled != want {
                        light.shadow_maps_enabled = want;
                    }
                }
            }
        }
        *was_shadows = true;
    } else if *was_shadows {
        for (_, _, _, mut light) in &mut map_lights {
            if light.shadow_maps_enabled {
                light.shadow_maps_enabled = false;
            }
        }
        for mut light in &mut combat_lights {
            if light.shadow_maps_enabled {
                light.shadow_maps_enabled = false;
            }
        }
        *was_shadows = false;
    }
}

/// Updates smoothed FPS / frame-time and live bypass notes for the Visual Lab Options screen (`#187`).
#[allow(clippy::too_many_arguments)]
pub fn update_visual_lab_diagnostics_system(
    time: Res<Time>,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    weather: Option<Res<WeatherConfig>>,
    portal_state: Res<SkyPortalState>,
    runtime: Res<VisualLabRuntimeAssets>,
    mut diag: ResMut<VisualLabDiagnostics>,
) {
    let dt = time.delta_secs();
    if dt > 1e-5 && dt < 1.0 {
        let inst_ms = dt * 1000.0;
        let inst_fps = 1.0 / dt;
        if diag.frame_time_ms <= 0.0 {
            diag.frame_time_ms = inst_ms;
            diag.smoothed_fps = inst_fps;
        } else {
            diag.frame_time_ms = diag.frame_time_ms * 0.92 + inst_ms * 0.08;
            diag.smoothed_fps = diag.smoothed_fps * 0.92 + inst_fps * 0.08;
        }
    }

    let eff = config.effective(settings.preset, loaded_map.map_name.as_deref());
    let w_kind = weather.as_ref().map_or(WeatherKind::None, |w| w.kind);
    diag.weather_kind = w_kind;
    diag.sky_ceiling_valid = runtime.ceiling_valid;
    diag.has_sky_portal = portal_state.effective().is_some();
    diag.sidecar_hits = runtime.sidecar_hits;

    diag.weather_note = if !eff.weather_surfaces {
        String::new()
    } else if w_kind == WeatherKind::None {
        "Idle: current map has no Rain/Snow weather".to_owned()
    } else if !runtime.ceiling_valid {
        "Auto-bypassed: SkyCeilingMap unavailable".to_owned()
    } else {
        format!("Active ({w_kind:?} surface modulation)")
    };

    diag.sky_atmosphere_note = if !eff.sky_atmosphere {
        String::new()
    } else if diag.has_sky_portal {
        "Auto-bypassed: 3D sky portal active".to_owned()
    } else if !diag.has_sun {
        "Horizon blend only (no q3map_sun halo)".to_owned()
    } else {
        "Active (horizon + sun halo)".to_owned()
    };
}

// -------------------------------------------------------------------------------------------------
// #188, #192, #193, #194, #195, #196 — Live Material Sync, Foliage Sway & Underwater Ripple
// -------------------------------------------------------------------------------------------------

/// Synchronizes active Visual Lab shader flags, uniforms, and shared textures (`SkyCeilingMap`,
/// sky reflection tint, sun direction, water fog, POM/micro-detail parameters) across all
/// [`Q3EnhancedMaterial`] assets whenever Visual Lab settings, map lighting, weather, or
/// underwater state change.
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
    mut last_state: Local<
        Option<(
            EffectiveVisualLab,
            VisualPreset,
            WeatherKind,
            bool,
            bool,
            usize,
        )>,
    >,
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
    if *last_state == Some(key)
        && !runtime.is_changed()
        && !fog_state.is_changed()
        && !settings.is_changed()
    {
        return;
    }
    *last_state = Some(key);

    let neutral = ensure_neutral_fallback_image(&mut runtime, &mut images);
    let ceiling_tex = runtime
        .ceiling_texture
        .clone()
        .unwrap_or_else(|| neutral.clone());

    let (water_fog_rgb, water_fog_density) = fog_state
        .water
        .map(|wf| {
            let lin = Color::srgb(wf.color.x, wf.color.y, wf.color.z).to_linear();
            let dens = match wf.mode {
                super::fog::FogMode::Linear { end, .. } => (1.0 / end.max(64.0)).clamp(0.002, 0.05),
                super::fog::FogMode::Exponential { density } => density.clamp(0.002, 0.05),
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

    let ids: Vec<AssetId<Q3EnhancedMaterial>> = materials.iter().map(|(id, _)| id).collect();
    for id in ids {
        let Some(mut mat) = materials.get_mut(id) else {
            continue;
        };
        let meta = mat.extension.params.exp_info.z;
        let base_flags = mat.extension.params.flags;
        // Preserve dynamic Q3_EXP_DIR_LIGHTGRID bit managed per-entity by lighting/viewmodel systems.
        let mut exp_flags = mat.extension.params.exp_info.x & super::material::Q3_EXP_DIR_LIGHTGRID;
        if !eff.dir_lightgrid {
            exp_flags = 0;
        }
        if eff.ibl {
            exp_flags |= Q3_EXP_IBL;
        }
        if eff.micro_detail && (meta & Q3_META_ALLOW_MICRO_DETAIL) != 0 {
            exp_flags |= Q3_EXP_MICRO_DETAIL;
        }
        if eff.pom && (meta & Q3_META_ALLOW_POM) != 0 && mat.extension.height_texture.is_some() {
            exp_flags |= Q3_EXP_POM;
        }
        if weather_flag != 0 {
            exp_flags |= weather_flag;
        }
        if eff.foliage && (meta & Q3_META_ALLOW_FOLIAGE_BACKLIGHT) != 0 {
            exp_flags |= Q3_EXP_FOLIAGE_BACKLIGHT;
        }
        if eff.water_depth && (base_flags & Q3_FLAG_IS_WATER) != 0 {
            exp_flags |= Q3_EXP_WATER_DEPTH;
        }
        if eff.underwater_fx {
            exp_flags |= Q3_EXP_UNDERWATER_CAUSTICS;
        }

        // #188 Unlock fuller PBR metalness on baked-lit metal props when IBL is active; restore when off.
        if (meta & Q3_META_BAKED_METAL) != 0 && settings.preset != VisualPreset::Classic {
            let orig_metal = mat.extension.params.exp_lg_directed.w;
            let has_mr_tex = mat.base.metallic_roughness_texture.is_some();
            let base_m = if has_mr_tex { 1.0 } else { orig_metal };
            let target_m = if eff.ibl { base_m * 0.85 } else { base_m * 0.3 };
            if (mat.base.metallic - target_m).abs() > 1e-3 {
                mat.base.metallic = target_m;
            }
        }

        mat.extension.params.exp_info.x = exp_flags;
        mat.extension.params.exp_params = params_vec;
        mat.extension.params.exp_sky_tint = sky_tint;
        mat.extension.params.exp_sun_dir = sun_dir;
        mat.extension.params.exp_wind = wind_vec;
        mat.extension.params.exp_water_fog = water_fog_vec;
        mat.extension.params.exp_ceiling_bounds = runtime.ceiling_bounds;
        if weather_flag != 0 {
            mat.extension.ceiling_texture = Some(ceiling_tex.clone());
        } else if mat.extension.ceiling_texture.is_none() {
            mat.extension.ceiling_texture = Some(neutral.clone());
        }
        if mat.extension.height_texture.is_none() {
            mat.extension.height_texture = Some(neutral.clone());
        }
    }
}

/// Rest-pose vertex buffer attached ONLY to explicitly non-solid / alpha-masked / `distanceCull`
/// foliage and banner batches for Visual Lab procedural wind sway (`#195`).
#[derive(Component, Debug, Clone)]
pub struct VisualLabFoliageSway {
    /// Undeformed Bevy Y-up vertex positions.
    pub rest_positions: Vec<[f32; 3]>,
    /// Per-vertex anchor weight in `[0.0, 1.0]` (`0.0` = anchored base, `1.0` = free tip).
    pub weights: Vec<f32>,
    /// Whether the mesh currently holds non-zero sway offsets.
    pub displaced: bool,
}

impl VisualLabFoliageSway {
    /// Builds sway capture from Bevy positions and UVs, anchoring the bottom of each quad/tuft
    /// (`1.0 - uv.y.clamp(0.0, 1.0)`) so grass and banners never detach from the ground/poles.
    #[must_use]
    pub fn from_geometry(positions: &[[f32; 3]], uvs: &[[f32; 2]]) -> Self {
        let weights = uvs
            .iter()
            .map(|uv| {
                let v = if uv[1] >= 0.0 && uv[1] <= 1.0 {
                    uv[1]
                } else {
                    uv[1].rem_euclid(1.0)
                };
                (1.0 - v).clamp(0.0, 1.0).powf(1.5)
            })
            .collect();
        Self {
            rest_positions: positions.to_vec(),
            weights,
            displaced: false,
        }
    }
}

/// Gently sways visible non-solid foliage & banner meshes using `WeatherConfig.wind` when
/// Visual Lab `r_expFoliage` is active, and restores exact rest geometry when toggled off (`#195`).
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
pub fn update_foliage_sway_system(
    time: Res<Time>,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    weather: Option<Res<WeatherConfig>>,
    mut meshes: ResMut<Assets<Mesh>>,
    mut query: Query<(
        &mut VisualLabFoliageSway,
        &Mesh3d,
        Option<&Visibility>,
        Option<&PvsCluster>,
    )>,
) {
    let eff = config.effective(settings.preset, loaded_map.map_name.as_deref());
    let wind = weather
        .as_ref()
        .map_or(Vec3::new(18.0, 0.0, 8.0), |w| w.wind);
    let wind_horiz = Vec2::new(wind.x, wind.z);
    let wind_dir = wind_horiz.normalize_or(Vec2::new(0.9, 0.43));
    let wind_amp = (wind_horiz.length() * 0.14).clamp(1.2, 3.8);
    let t = time.elapsed_secs();

    for (mut sway, mesh_handle, vis, _pvs) in &mut query {
        if !eff.foliage {
            if sway.displaced {
                if let Some(mut mesh) = meshes.get_mut(&mesh_handle.0)
                    && let Some(VertexAttributeValues::Float32x3(pos)) =
                        mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
                    && pos.len() == sway.rest_positions.len()
                {
                    pos.copy_from_slice(&sway.rest_positions);
                }
                sway.displaced = false;
            }
            continue;
        }
        if matches!(vis, Some(Visibility::Hidden)) {
            continue;
        }
        let Some(mut mesh) = meshes.get_mut(&mesh_handle.0) else {
            continue;
        };
        let Some(VertexAttributeValues::Float32x3(pos)) =
            mesh.attribute_mut(Mesh::ATTRIBUTE_POSITION)
        else {
            continue;
        };
        if pos.len() != sway.rest_positions.len() {
            continue;
        }
        for (dst, (rest, &w)) in pos
            .iter_mut()
            .zip(sway.rest_positions.iter().zip(sway.weights.iter()))
        {
            if w <= 1e-4 {
                *dst = *rest;
                continue;
            }
            let phase = rest[0] * 0.025 + rest[2] * 0.021 + t * 2.1;
            let gust = phase.sin() * 0.7 + (phase * 2.3 + 1.1).sin() * 0.3;
            let shift = gust * wind_amp * w;
            dst[0] = rest[0] + wind_dir.x * shift;
            dst[1] = rest[1] - (shift.abs() * 0.12);
            dst[2] = rest[2] + wind_dir.y * shift;
        }
        sway.displaced = true;
    }
}

/// Renders a subtle animated screen-edge lens ripple / caustic vignette when the player camera
/// is submerged (`GlobalFogState::underwater`) and Visual Lab `r_expUnderwaterFx` is enabled (`#196`).
pub fn render_underwater_ripple_overlay_system(
    mut contexts: EguiContexts,
    time: Res<Time>,
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    fog_state: Res<GlobalFogState>,
) {
    if !fog_state.underwater {
        return;
    }
    let eff = config.effective(settings.preset, loaded_map.map_name.as_deref());
    if !eff.underwater_fx {
        return;
    }
    let Ok(ctx) = contexts.ctx_mut() else {
        return;
    };
    let rect = ctx.content_rect();
    let painter = ctx.layer_painter(egui::LayerId::background());
    let t = time.elapsed_secs();

    let base_rgb = fog_state
        .water
        .map(|wf| wf.color.clamp(Vec3::splat(0.05), Vec3::ONE))
        .unwrap_or(Vec3::new(0.12, 0.32, 0.42));
    let r = (base_rgb.x * 255.0).round() as u8;
    let g = (base_rgb.y * 255.0).round() as u8;
    let b = (base_rgb.z * 255.0).round() as u8;

    // Subtle pulsing underwater tint + soft oscillating caustic bands around viewport edges.
    let pulse = (24.0 + (t * 2.4).sin() * 6.0).clamp(14.0, 34.0) as u8;
    painter.rect_filled(
        rect,
        0.0,
        egui::Color32::from_rgba_unmultiplied(r, g, b, pulse),
    );

    let bands = 6;
    for i in 0..bands {
        let phase = t * 1.4 + i as f32 * 1.05;
        let y = rect.top() + ((phase.sin() * 0.5 + 0.5) * rect.height());
        let alpha = ((phase.cos() * 0.5 + 0.5) * 14.0) as u8;
        let band_rect = egui::Rect::from_min_max(
            egui::pos2(rect.left(), y - 10.0),
            egui::pos2(rect.right(), y + 10.0),
        );
        painter.rect_filled(
            band_rect,
            0.0,
            egui::Color32::from_rgba_unmultiplied(
                r.saturating_add(70),
                g.saturating_add(90),
                b.saturating_add(100),
                alpha,
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_visual_lab_cvars_default_off_and_classic_bypasses_all() {
        let mut reg = CvarRegistry::new();
        for &(name, val) in VISUAL_LAB_CVARS {
            let _ = reg.register(name, val, CvarFlags::ARCHIVE);
        }
        let cfg = VisualLabConfig::from_registry(&reg);
        assert!(!cfg.enabled);
        assert_eq!(cfg.enabled_feature_count(), 0);
        assert!(!cfg.effective(VisualPreset::Enhanced, Some("oasis")).active);

        // Enable everything, verify Classic preset and per-map opt-out both force all-off.
        let mut all_on = VisualLabConfig {
            enabled: true,
            disabled_maps: "bremen, custom_indoor".to_owned(),
            ibl: true,
            dir_lightgrid: true,
            volumetric_fog: true,
            light_flicker: true,
            dynamic_shadows: true,
            micro_detail: true,
            multi_scale_normals: true,
            pom: true,
            weather_surfaces: true,
            foliage: true,
            water_depth: true,
            underwater_fx: true,
            ssr: true,
            aa_mode: VisualLabAaMode::Smaa,
            sharpen: 0.5,
            patch_subdivisions: 2,
            soft_particles: true,
            combat_debris: true,
            sky_atmosphere: true,
            pbr_sidecars: true,
            ..Default::default()
        };
        assert_eq!(all_on.enabled_feature_count(), 20);
        assert!(
            all_on
                .effective(VisualPreset::Enhanced, Some("oasis"))
                .active
        );
        assert!(
            !all_on
                .effective(VisualPreset::Classic, Some("oasis"))
                .active
        );
        assert!(
            !all_on
                .effective(VisualPreset::Enhanced, Some("maps/bremen.bsp"))
                .active
        );
        assert!(
            !all_on
                .effective(VisualPreset::Ultra, Some("CUSTOM_INDOOR"))
                .active
        );

        all_on.enabled = false;
        assert!(!all_on.effective(VisualPreset::Ultra, Some("oasis")).active);
    }

    #[test]
    fn reset_and_map_opt_out_helpers_roundtrip_cleanly() {
        let mut reg = CvarRegistry::new();
        for &(name, val) in VISUAL_LAB_CVARS {
            let _ = reg.register(name, val, CvarFlags::ARCHIVE);
        }
        reg.set("r_expEnabled", "1").unwrap();
        reg.set("r_expIbl", "1").unwrap();
        reg.set("r_expAaMode", "smaa").unwrap();
        assert!(toggle_map_disabled_in_cvars(&mut reg, "maps/GoldRush.bsp"));
        assert!(VisualLabConfig::from_registry(&reg).is_map_disabled(Some("goldrush")));
        assert!(!toggle_map_disabled_in_cvars(&mut reg, "goldrush"));
        assert!(!VisualLabConfig::from_registry(&reg).is_map_disabled(Some("goldrush")));

        reset_all_visual_lab_cvars(&mut reg);
        let after = VisualLabConfig::from_registry(&reg);
        assert_eq!(after, VisualLabConfig::default());
    }

    #[test]
    fn sidecar_resolver_rejects_traversal_and_non_cosmetic_suffixes() {
        let dir = std::env::temp_dir().join(format!("etgold-sidecar-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("textures/stone")).unwrap();
        let img = RgbaImage::from_pixel(4, 4, image::Rgba([128, 128, 255, 255]));
        img.save(dir.join("textures/stone/brick_n.png")).unwrap();
        img.save(dir.join("textures/stone/brick.png")).unwrap();

        assert!(resolve_cosmetic_sidecar_image(&dir, "textures/stone/brick", "_n").is_some());
        // Diffuse / alpha / path traversal are strictly rejected.
        assert!(resolve_cosmetic_sidecar_image(&dir, "textures/stone/brick", "").is_none());
        assert!(resolve_cosmetic_sidecar_image(&dir, "textures/stone/brick", "_d").is_none());
        assert!(resolve_cosmetic_sidecar_image(&dir, "../textures/stone/brick", "_n").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fallback_hemisphere_and_farbox_cubemaps_have_six_layers() {
        let (fb, tint) = build_fallback_hemisphere_cubemap(
            Vec3::new(0.2, 0.3, 0.5),
            Vec3::new(0.4, 0.45, 0.5),
            Vec3::new(0.1, 0.1, 0.1),
            Some(Vec3::Y),
            Vec3::ONE,
        );
        assert_eq!(fb.texture_descriptor.size.depth_or_array_layers, 6);
        assert!(tint.x > 0.0 && tint.y > 0.0 && tint.z > 0.0);

        let face = RgbaImage::from_pixel(8, 8, image::Rgba([180, 140, 100, 255]));
        let faces: [Option<RgbaImage>; 6] = [
            Some(face.clone()),
            Some(face.clone()),
            Some(face.clone()),
            Some(face.clone()),
            Some(face.clone()),
            Some(face),
        ];
        let (cube, sky_tint, horizon_tint) =
            build_sky_ibl_cubemap_from_farbox(&faces, Some(Vec3::Y), Vec3::ONE).expect("farbox");
        assert_eq!(cube.texture_descriptor.size.depth_or_array_layers, 6);
        assert!(sky_tint.x > sky_tint.z);
        assert!(horizon_tint.x > 0.0);
    }
}
