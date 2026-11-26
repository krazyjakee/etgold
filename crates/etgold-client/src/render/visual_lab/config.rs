//! Visual Lab configuration (`#187`): the `r_exp*` cvar table, [`VisualLabConfig`] mirrored
//! from the cvars, the resolved per-frame [`EffectiveVisualLab`] (master switch, Classic bypass,
//! per-map opt-out) and the cvar register / sync / reset / opt-out helpers.

use std::path::PathBuf;

use bevy::prelude::*;
use etgold_cvar::{CvarFlags, CvarRegistry};

use super::{PBR_SIDECAR_SUBDIR, VisualLabRuntimeAssets};
use crate::render::presets::VisualPreset;
use crate::ui::CvarStore;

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
