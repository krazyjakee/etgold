//! Visual Lab configuration: the `r_exp*` cvar table, [`VisualLabConfig`] mirrored
//! from the cvars, the resolved per-frame [`EffectiveVisualLab`] (master switch, Classic bypass,
//! per-map opt-out) and the cvar register / sync / reset / opt-out helpers.

use std::ops::{Deref, DerefMut};
use std::path::PathBuf;

use bevy::prelude::*;
use etgold_cvar::{CvarFlags, CvarRegistry};

use super::{PBR_SIDECAR_SUBDIR, VisualLabRuntimeAssets};
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::ui::CvarStore;

/// All Visual Lab experimental cvars and their safe off-by-default values.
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
    // #307 Lit smoke, dust & explosion particles
    ("r_expParticleLighting", "0"),
    // #308 Water mesh subdivision & vertex-animated surface waves
    ("r_expWaterTessellation", "0"),
    ("r_expWaterWaves", "0"),
    // #309 Alpha-cutout & foliage sun shadows
    ("r_expAlphaShadows", "0"),
    // #310 Local point-light volumetric scattering
    ("r_expVolumetricLocalLights", "0"),
    // #311 Manual texture mip bias
    ("r_expMipBias", "0.00"),
    // #312 Opt-in camera & object motion blur scale
    ("r_expMotionBlur", "0.00"),
    // #313 Shadow softness filtering & screen-space contact shadows
    ("r_expShadowFilter", "inherit"),
    ("r_expContactShadows", "0"),
    // #314 Tinted alpha / stained-glass sun light projections
    ("r_expTintedGlassShadows", "0"),
    // #315 Atmospheric timecycle / mood grading override
    ("r_expMoodPreset", "map"),
    // #316 Hardware ray-traced GI & shadows feasibility gate
    ("r_expRayTracing", "0"),
    // #374 VRR (G-Sync / FreeSync) smart frame pacing & low-latency cap
    ("r_expVrr", "0"),
    // #375 True per-object motion vectors & velocity-aware TAA / motion blur
    ("r_expMotionVectors", "0"),
    // #376 Frame-rate-independent smooth VFX, viewmodel & character sub-frame animations
    ("r_expSmoothAnimations", "0"),
    // CRT monitor post-process shader (ported from ninja-master crt.frag)
    ("r_expCrt", "0"),
    ("r_expCrtCurvature", "0.25"),
    ("r_expCrtScanlines", "0.35"),
];

/// Experimental anti-aliasing override mode (`r_expAaMode`).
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

/// Experimental shadow filtering method override (`r_expShadowFilter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Reflect)]
pub enum VisualLabShadowFilter {
    /// Keep Bevy's default shadow filtering (`Hardware2x2` / preset default).
    #[default]
    Inherit,
    /// Hardware 2x2 PCF (crisp, fastest).
    Hardware2x2,
    /// Smooth Gaussian 13-tap filter (Castano13).
    Gaussian,
    /// Jittered Temporal filter (Jimenez14; pairs best with TAA).
    Temporal,
}

impl VisualLabShadowFilter {
    /// Parses `r_expShadowFilter` (`"inherit"`/`"0"`, `"hardware2x2"`/`"1"`, `"gaussian"`/`"2"`, `"temporal"`/`"3"`).
    #[must_use]
    pub fn parse_cvar(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "hardware2x2" | "hardware" | "1" => Self::Hardware2x2,
            "gaussian" | "castano13" | "2" => Self::Gaussian,
            "temporal" | "jimenez14" | "3" => Self::Temporal,
            _ => Self::Inherit,
        }
    }

    /// Canonical cvar value.
    #[must_use]
    pub const fn cvar_value(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::Hardware2x2 => "hardware2x2",
            Self::Gaussian => "gaussian",
            Self::Temporal => "temporal",
        }
    }

    /// Human-readable label for Options UI.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Inherit => "Inherit (Default)",
            Self::Hardware2x2 => "Hardware 2x2 (Crisp)",
            Self::Gaussian => "Gaussian (Smooth)",
            Self::Temporal => "Temporal (Jittered / TAA)",
        }
    }

    /// All selectable modes in UI order.
    pub const ALL: [Self; 4] = [
        Self::Inherit,
        Self::Hardware2x2,
        Self::Gaussian,
        Self::Temporal,
    ];
}

/// Experimental atmospheric timecycle / mood grading preset (`r_expMoodPreset`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Reflect)]
pub enum VisualLabMoodPreset {
    /// Default: untouched map atmosphere & grading.
    #[default]
    Map,
    /// Warm late-afternoon sunlight, amber horizon & soft golden highlights.
    GoldenHour,
    /// Cool overcast daylight with softer contrast and desaturated slate haze.
    Overcast,
    /// Cool silver-blue moonlit atmosphere (keeps silhouettes readable).
    Moonlit,
    /// Desaturated high-character archival war-film colour grade.
    WarFilm,
}

impl VisualLabMoodPreset {
    /// Parses `r_expMoodPreset`.
    #[must_use]
    pub fn parse_cvar(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "golden_hour" | "golden" | "1" => Self::GoldenHour,
            "overcast" | "2" => Self::Overcast,
            "moonlit" | "night" | "3" => Self::Moonlit,
            "war_film" | "warfilm" | "film" | "4" => Self::WarFilm,
            _ => Self::Map,
        }
    }

    /// Canonical cvar value.
    #[must_use]
    pub const fn cvar_value(self) -> &'static str {
        match self {
            Self::Map => "map",
            Self::GoldenHour => "golden_hour",
            Self::Overcast => "overcast",
            Self::Moonlit => "moonlit",
            Self::WarFilm => "war_film",
        }
    }

    /// Human-readable label for Options UI.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Map => "Map Default",
            Self::GoldenHour => "Golden Hour",
            Self::Overcast => "Overcast",
            Self::Moonlit => "Moonlit",
            Self::WarFilm => "War Film",
        }
    }

    /// All selectable presets in UI order.
    pub const ALL: [Self; 5] = [
        Self::Map,
        Self::GoldenHour,
        Self::Overcast,
        Self::Moonlit,
        Self::WarFilm,
    ];
}

/// Live configuration mirrored from all `r_exp*` cvars.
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
    /// `#307`: Lit smoke, dust & explosion particles (BSP lightgrid + sun + combat lights).
    pub particle_lighting: bool,
    /// `#308`: Visual-only water mesh subdivision tier (`0` = stock, `1` = medium, `2` = high; map reload).
    pub water_tessellation: u8,
    /// `#308`: Vertex-animated Gerstner/sinusoidal surface waves on horizontal water.
    pub water_waves: bool,
    /// `#309`: Alpha-cutout (`AlphaMode::Mask`) & foliage sun shadow casting.
    pub alpha_shadows: bool,
    /// `#310`: Local point-light volumetric scattering on PVS-budgeted fire/combat lights.
    pub volumetric_local_lights: bool,
    /// `#311`: Manual camera texture mipmap LOD bias (`-1.5..=0.5`, `0.0` = disabled).
    pub mip_bias: f32,
    /// `#312`: Opt-in camera & object motion blur scale (`0.0..=1.0`, `0.0` = disabled).
    pub motion_blur: f32,
    /// `#313`: Camera shadow filtering method override (`inherit`/`hardware2x2`/`gaussian`/`temporal`).
    pub shadow_filter: VisualLabShadowFilter,
    /// `#313`: Screen-space depth-prepass contact shadows along sun direction.
    pub contact_shadows: bool,
    /// `#314`: Raster stained/tinted-glass sunlight projection cookies.
    pub tinted_glass_shadows: bool,
    /// `#315`: Atmospheric timecycle / mood grading preset (`map` = untouched).
    pub mood_preset: VisualLabMoodPreset,
    /// `#316`: Hardware ray-tracing feasibility gate (auto-bypasses when unsupported / unavailable).
    pub ray_tracing: bool,
    /// `#374`: VRR (G-Sync / FreeSync) smart frame pacing & low-latency cap (`r_expVrr`).
    pub vrr: bool,
    /// `#375`: True per-object motion vectors & velocity-aware TAA / motion blur (`r_expMotionVectors`).
    pub motion_vectors: bool,
    /// `#376`: Frame-rate-independent smooth VFX, viewmodel & character sub-frame animations
    /// (`r_expSmoothAnimations`).
    pub smooth_animations: bool,
    /// CRT monitor post-process shader (`r_expCrt`).
    pub crt: bool,
    /// CRT glass barrel curvature (`r_expCrtCurvature`, `0.0..=1.0`, default `0.25`).
    pub crt_curvature: f32,
    /// CRT scanline darkness / beam narrowing (`r_expCrtScanlines`, `0.0..=1.0`, default `0.35`).
    pub crt_scanlines: f32,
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
            particle_lighting: false,
            water_tessellation: 0,
            water_waves: false,
            alpha_shadows: false,
            volumetric_local_lights: false,
            mip_bias: 0.0,
            motion_blur: 0.0,
            shadow_filter: VisualLabShadowFilter::Inherit,
            contact_shadows: false,
            tinted_glass_shadows: false,
            mood_preset: VisualLabMoodPreset::Map,
            ray_tracing: false,
            vrr: false,
            motion_vectors: false,
            smooth_animations: false,
            crt: false,
            crt_curvature: super::crt::CRT_DEFAULT_CURVATURE,
            crt_scanlines: super::crt::CRT_DEFAULT_SCANLINES,
        }
    }
}

/// Normalized map stem helper (e.g., `"maps/Oasis.bsp"` -> `"oasis"`).
#[must_use]
pub fn canonical_map_stem(map_name: &str) -> String {
    etgold_vfs::normalize_map_name(map_name)
}

/// Normalizes a comma/semicolon/whitespace-separated `r_expDisabledMaps` list into a sorted,
/// deduplicated, comma-joined list of canonical map stems.
fn normalize_disabled_maps(raw: &str) -> String {
    let mut entries: Vec<String> = raw
        .split(|c: char| c == ',' || c == ';' || c.is_ascii_whitespace())
        .filter(|s| !s.is_empty())
        .map(canonical_map_stem)
        .filter(|s| !s.is_empty())
        .collect();
    entries.sort();
    entries.dedup();
    entries.join(",")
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
            cfg.disabled_maps = normalize_disabled_maps(v);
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
        if let Some(v) = reg.get_bool("r_expParticleLighting") {
            cfg.particle_lighting = v;
        }
        if let Some(v) = reg.get_i32("r_expWaterTessellation") {
            cfg.water_tessellation = v.clamp(0, 2) as u8;
        }
        if let Some(v) = reg.get_bool("r_expWaterWaves") {
            cfg.water_waves = v;
        }
        if let Some(v) = reg.get_bool("r_expAlphaShadows") {
            cfg.alpha_shadows = v;
        }
        if let Some(v) = reg.get_bool("r_expVolumetricLocalLights") {
            cfg.volumetric_local_lights = v;
        }
        if let Some(v) = reg.get_f32("r_expMipBias").filter(|v| v.is_finite()) {
            cfg.mip_bias = v.clamp(-1.5, 0.5);
        }
        if let Some(v) = reg.get_f32("r_expMotionBlur").filter(|v| v.is_finite()) {
            cfg.motion_blur = v.clamp(0.0, 1.0);
        }
        if let Some(v) = reg.get_str("r_expShadowFilter") {
            cfg.shadow_filter = VisualLabShadowFilter::parse_cvar(v);
        }
        if let Some(v) = reg.get_bool("r_expContactShadows") {
            cfg.contact_shadows = v;
        }
        if let Some(v) = reg.get_bool("r_expTintedGlassShadows") {
            cfg.tinted_glass_shadows = v;
        }
        if let Some(v) = reg.get_str("r_expMoodPreset") {
            cfg.mood_preset = VisualLabMoodPreset::parse_cvar(v);
        }
        if let Some(v) = reg.get_bool("r_expRayTracing") {
            cfg.ray_tracing = v;
        }
        if let Some(v) = reg.get_bool("r_expVrr") {
            cfg.vrr = v;
        }
        if let Some(v) = reg.get_bool("r_expMotionVectors") {
            cfg.motion_vectors = v;
        }
        if let Some(v) = reg.get_bool("r_expSmoothAnimations") {
            cfg.smooth_animations = v;
        }
        if let Some(v) = reg.get_bool("r_expCrt") {
            cfg.crt = v;
        }
        if let Some(v) = reg.get_f32("r_expCrtCurvature").filter(|v| v.is_finite()) {
            cfg.crt_curvature = v.clamp(0.0, 1.0);
        }
        if let Some(v) = reg.get_f32("r_expCrtScanlines").filter(|v| v.is_finite()) {
            cfg.crt_scanlines = v.clamp(0.0, 1.0);
        }
        cfg
    }

    /// Returns `true` when `map_name` is explicitly listed in [`Self::disabled_maps`].
    #[must_use]
    pub fn is_map_disabled(&self, map_name: Option<&str>) -> bool {
        if self.disabled_maps.is_empty() {
            return false;
        }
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
            .any(|entry| {
                // Entries read via `from_registry` are already canonical stems; avoid allocating
                // a fresh normalized String per entry on every match.
                let is_canonical = !entry
                    .bytes()
                    .any(|b| b.is_ascii_uppercase() || b == b'/' || b == b'\\')
                    && !entry.ends_with(".bsp");
                if is_canonical {
                    entry == stem
                } else {
                    canonical_map_stem(entry) == stem
                }
            })
    }

    /// Extracts the shared [`VisualLabFeatures`] toggles/parameters from this config.
    #[must_use]
    pub const fn features(&self) -> VisualLabFeatures {
        VisualLabFeatures {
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
            particle_lighting: self.particle_lighting,
            water_tessellation: self.water_tessellation,
            water_waves: self.water_waves,
            alpha_shadows: self.alpha_shadows,
            volumetric_local_lights: self.volumetric_local_lights,
            mip_bias: self.mip_bias,
            motion_blur: self.motion_blur,
            shadow_filter: self.shadow_filter,
            contact_shadows: self.contact_shadows,
            tinted_glass_shadows: self.tinted_glass_shadows,
            mood_preset: self.mood_preset,
            ray_tracing: self.ray_tracing,
            vrr: self.vrr,
            motion_vectors: self.motion_vectors,
            smooth_animations: self.smooth_animations,
            crt: self.crt,
            crt_curvature: self.crt_curvature,
            crt_scanlines: self.crt_scanlines,
        }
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
            features: self.features(),
        }
    }

    /// Counts how many individual experimental toggles/overrides are currently turned on.
    #[must_use]
    pub fn enabled_feature_count(&self) -> usize {
        self.features().enabled_count()
    }
}

/// Shared experimental Visual Lab feature flags and parameters.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct VisualLabFeatures {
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
    pub particle_lighting: bool,
    pub water_tessellation: u8,
    pub water_waves: bool,
    pub alpha_shadows: bool,
    pub volumetric_local_lights: bool,
    pub mip_bias: f32,
    pub motion_blur: f32,
    pub shadow_filter: VisualLabShadowFilter,
    pub contact_shadows: bool,
    pub tinted_glass_shadows: bool,
    pub mood_preset: VisualLabMoodPreset,
    pub ray_tracing: bool,
    pub vrr: bool,
    pub motion_vectors: bool,
    pub smooth_animations: bool,
    pub crt: bool,
    pub crt_curvature: f32,
    pub crt_scanlines: f32,
}

impl VisualLabFeatures {
    /// Counts how many individual experimental toggles/overrides are currently turned on.
    #[must_use]
    pub fn enabled_count(&self) -> usize {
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
            + usize::from(self.particle_lighting)
            + usize::from(self.water_tessellation > 0)
            + usize::from(self.water_waves)
            + usize::from(self.alpha_shadows)
            + usize::from(self.volumetric_local_lights)
            + usize::from(self.mip_bias.abs() > 0.001)
            + usize::from(self.motion_blur > 0.001)
            + usize::from(self.shadow_filter != VisualLabShadowFilter::Inherit)
            + usize::from(self.contact_shadows)
            + usize::from(self.tinted_glass_shadows)
            + usize::from(self.mood_preset != VisualLabMoodPreset::Map)
            + usize::from(self.ray_tracing)
            + usize::from(self.vrr)
            + usize::from(self.motion_vectors)
            + usize::from(self.smooth_animations)
            + usize::from(self.crt)
    }
}

/// Resolved per-frame experimental flags after applying master switch, Classic preset bypass,
/// and per-map opt-out (`r_expDisabledMaps`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct EffectiveVisualLab {
    /// Master resolved gate (`true` only when enabled, non-Classic, and map not opted out).
    pub active: bool,
    /// Resolved feature flags and parameters (accessible directly via [`Deref`]).
    pub features: VisualLabFeatures,
}

impl Deref for EffectiveVisualLab {
    type Target = VisualLabFeatures;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.features
    }
}

impl DerefMut for EffectiveVisualLab {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.features
    }
}

/// Cached per-frame resolved [`EffectiveVisualLab`] resource, refreshed only when
/// [`VisualLabConfig`], [`RenderSettings`], or [`LoadedMapAssets`] changes so consumer systems
/// avoid recomputing `config.effective(...)` and normalizing map names every frame.
#[derive(Resource, Debug, Clone, Copy, Default, PartialEq)]
pub struct CachedEffectiveVisualLab(pub EffectiveVisualLab);

impl CachedEffectiveVisualLab {
    /// Returns the cached [`EffectiveVisualLab`] when present, falling back to on-the-fly
    /// evaluation in minimal unit-test apps that do not register
    /// [`refresh_effective_visual_lab_system`].
    #[inline]
    #[must_use]
    pub fn resolve(
        cached: Option<&Self>,
        config: &VisualLabConfig,
        settings: &RenderSettings,
        loaded_map: &LoadedMapAssets,
    ) -> EffectiveVisualLab {
        cached.map_or_else(
            || config.effective(settings.preset, loaded_map.map_name.as_deref()),
            |c| c.0,
        )
    }
}

/// Recomputes [`CachedEffectiveVisualLab`] only when [`VisualLabConfig`], [`RenderSettings`],
/// or [`LoadedMapAssets`] changes.
pub fn refresh_effective_visual_lab_system(
    config: Res<VisualLabConfig>,
    settings: Res<RenderSettings>,
    loaded_map: Res<LoadedMapAssets>,
    mut cached: ResMut<CachedEffectiveVisualLab>,
    mut initialized: Local<bool>,
) {
    if *initialized && !config.is_changed() && !settings.is_changed() && !loaded_map.is_changed() {
        return;
    }
    *initialized = true;
    let next = config.effective(settings.preset, loaded_map.map_name.as_deref());
    if cached.0 != next {
        cached.0 = next;
    }
}

/// Resets every `r_exp*` cvar to its safe off-by-default value.
pub fn reset_all_visual_lab_cvars(reg: &mut CvarRegistry) {
    for &(name, default_val) in VISUAL_LAB_CVARS {
        let _ = reg.set(name, default_val);
    }
}

/// Adds or removes `map_name` from `r_expDisabledMaps`.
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
/// `fs_homepath` for the local cosmetic PBR sidecar directory.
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
