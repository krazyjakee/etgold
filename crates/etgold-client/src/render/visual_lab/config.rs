//! Visual Lab configuration (`#187`, `#13`): the `r_exp*` cvar table, graduated `ET Gold`
//! enhancement defaults ([`GraduatedEnhancements`]), [`VisualLabConfig`] mirrored from the cvars,
//! the resolved per-frame [`EffectiveVisualLab`] (graduated vs experimental master switch,
//! Classic bypass, per-map opt-out), and the cvar register / sync / reset / opt-out helpers.

use std::path::PathBuf;

use bevy::prelude::*;
use etgold_cvar::{CvarFlags, CvarRegistry};

use super::{PBR_SIDECAR_SUBDIR, VisualLabRuntimeAssets};
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::ui::CvarStore;

/// All Visual Lab cvars and their defaults (`#187`–`#202`, `#13`).
///
/// Calibrated core features graduated into `VisualPreset::EtGold` default On (`"1"` /
/// `"gaussian"`) and run under `ET Gold` even when `r_expEnabled == 0` (strictly bypassed under
/// `VisualPreset::Classic` or `r_expDisabledMaps`). Opt-in experimental features default Off and
/// remain gated behind `r_expEnabled == 1`.
pub const VISUAL_LAB_CVARS: &[(&str, &str)] = &[
    // #187 Experimental master switch & per-map opt-out
    ("r_expEnabled", "0"),
    ("r_expDisabledMaps", ""),
    // #188 / #10 / #13 Sky-derived HDR IBL (graduated into ET Gold)
    ("r_expIbl", "1"),
    ("r_expIblIntensity", "0.75"),
    // #189 / #12 / #13 Directional BSP lightgrid (graduated into ET Gold)
    ("r_expDirLightgrid", "1"),
    // #190 Volumetric sun shafts (experimental opt-in)
    ("r_expVolumetricFog", "0"),
    ("r_expVolumetricIntensity", "0.60"),
    // #191 Organic flame flicker & budgeted dynamic shadows (experimental opt-in)
    ("r_expLightFlicker", "0"),
    ("r_expDynamicShadows", "0"),
    // #192 / #13 World-space procedural micro-detail (graduated into ET Gold)
    ("r_expMicroDetail", "1"),
    ("r_expMicroDetailStrength", "0.45"),
    // #193 Multi-scale height pre-bake & POM (deprecated opt-in; procedural 512px normals stay active)
    ("r_expMultiScaleNormals", "0"),
    ("r_expPom", "0"),
    // #194 / #13 SkyCeilingMap weather wetness/ripples (graduated into ET Gold)
    ("r_expWeatherSurfaces", "1"),
    // #195 Foliage wind sway & backlight (graduated into ET Gold)
    ("r_expFoliage", "1"),
    // #196 Depth-aware water & underwater caustics/ripple (experimental opt-in)
    ("r_expWaterDepth", "0"),
    ("r_expUnderwaterFx", "0"),
    // #197 Screen-space reflections (experimental opt-in)
    ("r_expSsr", "0"),
    // #198 SMAA & CAS sharpening (deprecated opt-in; standard r_antialiasing leads in ET Gold)
    ("r_expAaMode", "inherit"),
    ("r_expSharpen", "0.00"),
    // #199 Adaptive Bezier patch tessellation (deprecated opt-in; stock sub=6 default)
    ("r_expPatchSubdivisions", "0"),
    // #200 Soft depth-blended particles & 3D casings / surface debris (experimental opt-in)
    ("r_expSoftParticles", "0"),
    ("r_expCombatDebris", "0"),
    // #201 Sky-to-fog horizon blending & cloud-veiled sun halo (graduated into ET Gold)
    ("r_expSkyAtmosphere", "1"),
    // #202 / #14 / #13 Local cosmetic PBR sidecar loader (graduated into ET Gold)
    ("r_expPbrSidecars", "1"),
    // #307 Lit smoke, dust & explosion particles (experimental opt-in)
    ("r_expParticleLighting", "0"),
    // #308 Water mesh subdivision & vertex-animated surface waves (experimental opt-in)
    ("r_expWaterTessellation", "0"),
    ("r_expWaterWaves", "0"),
    // #309 / #13 Alpha-cutout & foliage sun shadows (graduated into ET Gold)
    ("r_expAlphaShadows", "1"),
    // #310 Local point-light volumetric scattering (experimental opt-in)
    ("r_expVolumetricLocalLights", "0"),
    // #311 Texture mip bias (deprecated opt-in)
    ("r_expMipBias", "0.00"),
    // #312 Opt-in camera & object motion blur scale (experimental opt-in)
    ("r_expMotionBlur", "0.00"),
    // #313 / #13 Shadow softness filtering (graduated) & contact shadows (deprecated opt-in)
    ("r_expShadowFilter", "gaussian"),
    ("r_expContactShadows", "0"),
    // #314 Tinted alpha / stained-glass sun light projections (experimental opt-in)
    ("r_expTintedGlassShadows", "0"),
    // #315 Atmospheric timecycle / mood grading override (experimental opt-in)
    ("r_expMoodPreset", "map"),
    // #316 Hardware ray-traced GI & shadows feasibility gate (experimental opt-in)
    ("r_expRayTracing", "0"),
    // #374 VRR (G-Sync / FreeSync) smart frame pacing & low-latency cap (experimental opt-in)
    ("r_expVrr", "0"),
    // #375 True per-object motion vectors & velocity-aware TAA / motion blur (experimental opt-in)
    ("r_expMotionVectors", "0"),
    // #376 Smooth VFX, viewmodel & character sub-frame animations (experimental opt-in)
    ("r_expSmoothAnimations", "0"),
    // CRT monitor post-process shader (ported from ninja-master crt.frag; experimental opt-in)
    ("r_expCrt", "0"),
    ("r_expCrtCurvature", "0.25"),
    ("r_expCrtScanlines", "0.35"),
    // Graduated lighting/atmosphere & deprecated high-cost extras
    ("r_expLightmapAo", "0.85"),
    ("r_expHybridSun", "0.72"),
    ("r_expMaterialRealism", "0"),
    ("r_expAerialPerspective", "0.28"),
    ("r_expInteriorLights", "0"),
    // #9 Load-time BSP deluxemaps (deprecated opt-in; map reload)
    ("r_expDeluxemaps", "0"),
    ("r_expTonemap", "inherit"),
    ("r_expContrast", "1.00"),
    ("r_expSaturation", "1.00"),
    // Night lighting realism (graduated into ET Gold): night-only HDR lamp/window glow + bloom,
    // scotopic (Purkinje) night vision, shadow-lift grading, nearest-lamp specular budget,
    // in-air lamp scattering and narrow eye adaptation. Scales `0.0..=1.0`.
    ("r_expNightLighting", "1.00"),
    // Player/model shadows cast by the nearest street lamps on night maps (experimental opt-in).
    ("r_expLampShadows", "0"),
];

/// Cvars graduated into the default `VisualPreset::EtGold` preset (`#13`), as
/// `(cvar_name, etgold_default, classic_off)`.
pub const GRADUATED_VISUAL_LAB_CVARS: &[(&str, &str, &str)] = &[
    ("r_expIbl", "1", "0"),
    ("r_expDirLightgrid", "1", "0"),
    ("r_expMicroDetail", "1", "0"),
    ("r_expWeatherSurfaces", "1", "0"),
    ("r_expFoliage", "1", "0"),
    ("r_expSkyAtmosphere", "1", "0"),
    ("r_expPbrSidecars", "1", "0"),
    ("r_expAlphaShadows", "1", "0"),
    ("r_expShadowFilter", "gaussian", "inherit"),
    ("r_expLightmapAo", "0.85", "0.00"),
    ("r_expHybridSun", "0.72", "0.00"),
    ("r_expAerialPerspective", "0.28", "0.00"),
];

/// Returns `true` when `cvar` controls one of the calibrated features graduated into default
/// `VisualPreset::EtGold` (`#13`) rather than an opt-in experimental feature behind
/// `r_expEnabled`.
#[must_use]
pub fn is_graduated_visual_lab_cvar(cvar: &str) -> bool {
    GRADUATED_VISUAL_LAB_CVARS
        .iter()
        .any(|&(name, _, _)| name.eq_ignore_ascii_case(cvar))
}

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

/// Experimental shadow filtering method override (`r_expShadowFilter`, `#313`).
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

/// Experimental tonemapping operator override (`r_expTonemap`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Reflect)]
pub enum VisualLabTonemap {
    /// Inherit the active preset's tonemapper (`TonyMcMapface` in ET Gold).
    #[default]
    Inherit,
    /// TonyMcMapface (neutral, smooth highlight rolloff).
    TonyMcMapface,
    /// AgX (filmic look with natural snow/highlight desaturation and rich shadows).
    AgX,
    /// ACES Fitted (high-contrast cinema S-curve).
    AcesFitted,
    /// Blender Filmic (high dynamic range filmic curve).
    BlenderFilmic,
}

impl VisualLabTonemap {
    /// Parses `r_expTonemap`.
    #[must_use]
    pub fn parse_cvar(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "tonymcmapface" | "tony" | "1" => Self::TonyMcMapface,
            "agx" | "2" => Self::AgX,
            "aces" | "acesfitted" | "aces_fitted" | "3" => Self::AcesFitted,
            "blender" | "blenderfilmic" | "blender_filmic" | "filmic" | "4" => Self::BlenderFilmic,
            _ => Self::Inherit,
        }
    }

    /// Canonical cvar value.
    #[must_use]
    pub const fn cvar_value(self) -> &'static str {
        match self {
            Self::Inherit => "inherit",
            Self::TonyMcMapface => "tonymcmapface",
            Self::AgX => "agx",
            Self::AcesFitted => "aces",
            Self::BlenderFilmic => "blender",
        }
    }
}

/// Experimental atmospheric timecycle / mood grading preset (`r_expMoodPreset`, `#315`).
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

/// Graduated `ET Gold` enhancement toggles (`#13`) shared across visual presets, hardware
/// auto-configuration, and **Options → SYSTEM → Graphics**.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Reflect)]
pub struct GraduatedEnhancements {
    /// `r_expIbl`: HDR sky-derived IBL + local interior weighting (`#188`, `#10`).
    pub ibl: bool,
    /// `r_expDirLightgrid`: Directional BSP lightgrid shading on characters/props (`#189`, `#12`).
    pub dir_lightgrid: bool,
    /// `r_expMicroDetail`: Selective close-range procedural micro-detail (`#192`).
    pub micro_detail: bool,
    /// `r_expMultiScaleNormals`: Multi-scale procedural normals at map load (`#193`, `#15`).
    pub multi_scale_normals: bool,
    /// `r_expPom`: Lightweight Parallax Occlusion Mapping on static architectural walls (`#193`).
    pub pom: bool,
    /// `r_expWeatherSurfaces`: `SkyCeilingMap` rain wetness/ripples & snow frost glint (`#194`).
    pub weather_surfaces: bool,
    /// `r_expFoliage`: Foliage wind sway & sun backlight translucency (`#195`).
    pub foliage: bool,
    /// `r_expAaMode`: Crisp post-process AA override (`smaa` in ET Gold).
    pub aa_mode: VisualLabAaMode,
    /// `r_expSharpen`: Contrast Adaptive Sharpening strength in percent (`0..=100`).
    pub sharpen_pct: u8,
    /// `r_expPatchSubdivisions`: Adaptive Bezier patch tessellation tier (`0..=2`).
    pub patch_subdivisions: u8,
    /// `r_expSkyAtmosphere`: Cloud-veiled `q3map_sun` Mie halo & horizon blending (`#201`).
    pub sky_atmosphere: bool,
    /// `r_expPbrSidecars`: Auto-load installed cosmetic PBR sidecar packs (`#202`, `#14`).
    pub pbr_sidecars: bool,
    /// `r_expAlphaShadows`: Alpha-cutout & foliage sun shadows (`#309`).
    pub alpha_shadows: bool,
    /// `r_expMipBias`: Camera texture LOD bias in hundredths (`-150..=50`).
    pub mip_bias_hundredths: i16,
    /// `r_expShadowFilter`: Directional shadow softness filtering (`#313`).
    pub shadow_filter: VisualLabShadowFilter,
    /// `r_expContactShadows`: Screen-space sun contact shadows (`#313`).
    pub contact_shadows: bool,
    /// `r_expLightmapAo`: Lightmapped SSAO + ORM cavity AO strength in percent (`0..=100`).
    pub lightmap_ao_pct: u8,
    /// `r_expHybridSun`: Hybrid real-time CSM sun + cool sky GI strength in percent (`0..=100`).
    pub hybrid_sun_pct: u8,
    /// `r_expMaterialRealism`: Snow crust/glints, concrete macro weathering & foliage rim.
    pub material_realism: bool,
    /// `r_expAerialPerspective`: Physical distance/height depth haze in percent (`0..=100`).
    pub aerial_perspective_pct: u8,
    /// `r_expInteriorLights`: Warm real-time interior point-light diffuse spill.
    pub interior_lights: bool,
}

impl Default for GraduatedEnhancements {
    fn default() -> Self {
        Self::et_gold()
    }
}

impl GraduatedEnhancements {
    /// Calibrated `ET Gold` defaults (high-value graduated enhancements active; heavy deprecated
    /// features off by default behind the Visual Lab Deprecated section).
    #[must_use]
    pub const fn et_gold() -> Self {
        Self {
            ibl: true,
            dir_lightgrid: true,
            micro_detail: true,
            multi_scale_normals: false,
            pom: false,
            weather_surfaces: true,
            foliage: true,
            aa_mode: VisualLabAaMode::Inherit,
            sharpen_pct: 0,
            patch_subdivisions: 0,
            sky_atmosphere: true,
            pbr_sidecars: true,
            alpha_shadows: true,
            mip_bias_hundredths: 0,
            shadow_filter: VisualLabShadowFilter::Gaussian,
            contact_shadows: false,
            lightmap_ao_pct: 85,
            hybrid_sun_pct: 72,
            material_realism: false,
            aerial_perspective_pct: 28,
            interior_lights: false,
        }
    }

    /// Strict `Classic` SDR stock parity (every graduated enhancement off).
    #[must_use]
    pub const fn classic() -> Self {
        Self {
            ibl: false,
            dir_lightgrid: false,
            micro_detail: false,
            multi_scale_normals: false,
            pom: false,
            weather_surfaces: false,
            foliage: false,
            aa_mode: VisualLabAaMode::Inherit,
            sharpen_pct: 0,
            patch_subdivisions: 0,
            sky_atmosphere: false,
            pbr_sidecars: false,
            alpha_shadows: false,
            mip_bias_hundredths: 0,
            shadow_filter: VisualLabShadowFilter::Inherit,
            contact_shadows: false,
            lightmap_ao_pct: 0,
            hybrid_sun_pct: 0,
            material_realism: false,
            aerial_perspective_pct: 0,
            interior_lights: false,
        }
    }

    /// Balanced Mid-tier profile (`HardwareTier::Mid`): uses crisp hardware 2×2 shadow PCF and
    /// skips foliage alpha-cutout shadows so iGPUs / modest discrete GPUs maintain high frame
    /// rates while keeping triplanar micro-detail, HDR sky IBL, and hybrid sun shadows.
    #[must_use]
    pub const fn balanced_mid() -> Self {
        Self {
            alpha_shadows: false,
            shadow_filter: VisualLabShadowFilter::Hardware2x2,
            ..Self::et_gold()
        }
    }

    /// Lightweight Low-tier profile (`HardwareTier::Low` non-classic): keeps lightweight
    /// directional model lighting and optional installed sidecars while disabling heavier passes.
    #[must_use]
    pub const fn lightweight_low() -> Self {
        Self {
            dir_lightgrid: true,
            pbr_sidecars: true,
            ..Self::classic()
        }
    }

    /// Returns the graduated enhancement profile matching `preset`.
    #[must_use]
    pub const fn for_preset(preset: VisualPreset) -> Self {
        match preset {
            VisualPreset::EtGold => Self::et_gold(),
            VisualPreset::Classic => Self::classic(),
        }
    }

    /// Reads the graduated enhancement cvars from `reg`, leaving fields untouched when their
    /// cvar is not yet registered.
    pub fn sync_from_cvars(&mut self, reg: &CvarRegistry) {
        if let Some(v) = reg.get_bool("r_expIbl") {
            self.ibl = v;
        }
        if let Some(v) = reg.get_bool("r_expDirLightgrid") {
            self.dir_lightgrid = v;
        }
        if let Some(v) = reg.get_bool("r_expMicroDetail") {
            self.micro_detail = v;
        }
        if let Some(v) = reg.get_bool("r_expMultiScaleNormals") {
            self.multi_scale_normals = v;
        }
        if let Some(v) = reg.get_bool("r_expPom") {
            self.pom = v;
        }
        if let Some(v) = reg.get_bool("r_expWeatherSurfaces") {
            self.weather_surfaces = v;
        }
        if let Some(v) = reg.get_bool("r_expFoliage") {
            self.foliage = v;
        }
        if let Some(v) = reg.get_str("r_expAaMode") {
            self.aa_mode = VisualLabAaMode::parse_cvar(v);
        }
        if let Some(v) = reg.get_f32("r_expSharpen").filter(|v| v.is_finite()) {
            self.sharpen_pct = (v.clamp(0.0, 1.0) * 100.0).round() as u8;
        }
        if let Some(v) = reg.get_i32("r_expPatchSubdivisions") {
            self.patch_subdivisions = v.clamp(0, 2) as u8;
        }
        if let Some(v) = reg.get_bool("r_expSkyAtmosphere") {
            self.sky_atmosphere = v;
        }
        if let Some(v) = reg.get_bool("r_expPbrSidecars") {
            self.pbr_sidecars = v;
        }
        if let Some(v) = reg.get_bool("r_expAlphaShadows") {
            self.alpha_shadows = v;
        }
        if let Some(v) = reg.get_f32("r_expMipBias").filter(|v| v.is_finite()) {
            self.mip_bias_hundredths = (v.clamp(-1.5, 0.5) * 100.0).round() as i16;
        }
        if let Some(v) = reg.get_str("r_expShadowFilter") {
            self.shadow_filter = VisualLabShadowFilter::parse_cvar(v);
        }
        if let Some(v) = reg.get_bool("r_expContactShadows") {
            self.contact_shadows = v;
        }
        if let Some(v) = reg.get_f32("r_expLightmapAo").filter(|v| v.is_finite()) {
            self.lightmap_ao_pct = (v.clamp(0.0, 1.0) * 100.0).round() as u8;
        }
        if let Some(v) = reg.get_f32("r_expHybridSun").filter(|v| v.is_finite()) {
            self.hybrid_sun_pct = (v.clamp(0.0, 1.0) * 100.0).round() as u8;
        }
        if let Some(v) = reg.get_bool("r_expMaterialRealism") {
            self.material_realism = v;
        }
        if let Some(v) = reg
            .get_f32("r_expAerialPerspective")
            .filter(|v| v.is_finite())
        {
            self.aerial_perspective_pct = (v.clamp(0.0, 1.0) * 100.0).round() as u8;
        }
        if let Some(v) = reg.get_bool("r_expInteriorLights") {
            self.interior_lights = v;
        }
    }

    /// Writes all graduated enhancement cvars into `reg`.
    pub fn write_to_cvars(self, reg: &mut CvarRegistry) {
        let _ = reg.set_bool("r_expIbl", self.ibl);
        let _ = reg.set_bool("r_expDirLightgrid", self.dir_lightgrid);
        let _ = reg.set_bool("r_expMicroDetail", self.micro_detail);
        let _ = reg.set_bool("r_expMultiScaleNormals", self.multi_scale_normals);
        let _ = reg.set_bool("r_expPom", self.pom);
        let _ = reg.set_bool("r_expWeatherSurfaces", self.weather_surfaces);
        let _ = reg.set_bool("r_expFoliage", self.foliage);
        let _ = reg.set("r_expAaMode", self.aa_mode.cvar_value());
        let _ = reg.set(
            "r_expSharpen",
            &format!("{:.2}", f32::from(self.sharpen_pct) / 100.0),
        );
        let _ = reg.set_i32("r_expPatchSubdivisions", i32::from(self.patch_subdivisions));
        let _ = reg.set_bool("r_expSkyAtmosphere", self.sky_atmosphere);
        let _ = reg.set_bool("r_expPbrSidecars", self.pbr_sidecars);
        let _ = reg.set_bool("r_expAlphaShadows", self.alpha_shadows);
        let _ = reg.set(
            "r_expMipBias",
            &format!("{:.2}", f32::from(self.mip_bias_hundredths) / 100.0),
        );
        let _ = reg.set("r_expShadowFilter", self.shadow_filter.cvar_value());
        let _ = reg.set_bool("r_expContactShadows", self.contact_shadows);
        let _ = reg.set(
            "r_expLightmapAo",
            &format!("{:.2}", f32::from(self.lightmap_ao_pct) / 100.0),
        );
        let _ = reg.set(
            "r_expHybridSun",
            &format!("{:.2}", f32::from(self.hybrid_sun_pct) / 100.0),
        );
        let _ = reg.set_bool("r_expMaterialRealism", self.material_realism);
        let _ = reg.set(
            "r_expAerialPerspective",
            &format!("{:.2}", f32::from(self.aerial_perspective_pct) / 100.0),
        );
        let _ = reg.set_bool("r_expInteriorLights", self.interior_lights);
    }
}

/// Writes the 10 graduated Visual Lab cvars matching `preset` (`ET Gold` defaults vs `Classic`
/// strict Off, `#13`).
pub fn write_graduated_visual_lab_cvars(reg: &mut CvarRegistry, preset: VisualPreset) {
    GraduatedEnhancements::for_preset(preset).write_to_cvars(reg);
}

/// Live configuration mirrored from all `r_exp*` cvars (`#187`–`#202`, `#13`).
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
    /// Lightmapped SSAO + ORM cavity AO modulation strength (`r_expLightmapAo`, `0.0..=1.0`).
    pub lightmap_ao: f32,
    /// Hybrid real-time CSM sun + baked indirect GI split (`r_expHybridSun`, `0.0..=1.0`).
    pub hybrid_sun: f32,
    /// Upgraded snow/concrete/foliage material realism (`r_expMaterialRealism`).
    pub material_realism: bool,
    /// Physical distance/height aerial perspective haze (`r_expAerialPerspective`, `0.0..=1.0`).
    pub aerial_perspective: f32,
    /// Real-time warm interior point-light diffuse spill (`r_expInteriorLights`, deprecated).
    pub interior_lights: bool,
    /// Load-time BSP directional deluxemaps (`r_expDeluxemaps`, deprecated; map reload).
    pub deluxemaps: bool,
    /// Experimental tonemapper override (`r_expTonemap`).
    pub tonemap: VisualLabTonemap,
    /// Post-grade contrast multiplier (`r_expContrast`, `0.8..=1.5`).
    pub contrast: f32,
    /// Post-grade saturation multiplier (`r_expSaturation`, `0.5..=1.6`).
    pub saturation: f32,
    /// Night lighting realism strength (`r_expNightLighting`, `0.0..=1.0`, graduated).
    pub night_lighting: f32,
    /// Model shadows from the nearest street lamps on night maps (`r_expLampShadows`).
    pub lamp_shadows: bool,
}

impl VisualLabConfig {
    /// Returns a [`VisualLabConfig`] with every graduated and experimental toggle disabled,
    /// preserving calibrated intensity/strength defaults.
    #[must_use]
    pub fn all_off() -> Self {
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
            lightmap_ao: 0.0,
            hybrid_sun: 0.0,
            material_realism: false,
            aerial_perspective: 0.0,
            interior_lights: false,
            deluxemaps: false,
            tonemap: VisualLabTonemap::Inherit,
            contrast: 1.0,
            saturation: 1.0,
            night_lighting: 0.0,
            lamp_shadows: false,
        }
    }
}

impl Default for VisualLabConfig {
    /// Matches [`VISUAL_LAB_CVARS`]: calibrated graduated `ET Gold` Crisp Alpine features default
    /// On (`#13`), while `r_expEnabled` and every opt-in experimental feature default Off.
    fn default() -> Self {
        let g = GraduatedEnhancements::et_gold();
        Self {
            ibl: g.ibl,
            dir_lightgrid: g.dir_lightgrid,
            micro_detail: g.micro_detail,
            multi_scale_normals: g.multi_scale_normals,
            pom: g.pom,
            weather_surfaces: g.weather_surfaces,
            foliage: g.foliage,
            aa_mode: g.aa_mode,
            sharpen: f32::from(g.sharpen_pct) / 100.0,
            patch_subdivisions: g.patch_subdivisions,
            sky_atmosphere: g.sky_atmosphere,
            pbr_sidecars: g.pbr_sidecars,
            alpha_shadows: g.alpha_shadows,
            mip_bias: f32::from(g.mip_bias_hundredths) / 100.0,
            shadow_filter: g.shadow_filter,
            contact_shadows: g.contact_shadows,
            lightmap_ao: f32::from(g.lightmap_ao_pct) / 100.0,
            hybrid_sun: f32::from(g.hybrid_sun_pct) / 100.0,
            material_realism: g.material_realism,
            aerial_perspective: f32::from(g.aerial_perspective_pct) / 100.0,
            interior_lights: g.interior_lights,
            night_lighting: 1.0,
            ..Self::all_off()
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

/// Normalizes a comma/semicolon/whitespace-separated `r_expDisabledMaps` list into a sorted,
/// deduplicated, comma-joined list of canonical map stems (`#337`).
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
        if let Some(v) = reg.get_f32("r_expLightmapAo").filter(|v| v.is_finite()) {
            cfg.lightmap_ao = v.clamp(0.0, 1.0);
        }
        if let Some(v) = reg.get_f32("r_expHybridSun").filter(|v| v.is_finite()) {
            cfg.hybrid_sun = v.clamp(0.0, 1.0);
        }
        if let Some(v) = reg.get_bool("r_expMaterialRealism") {
            cfg.material_realism = v;
        }
        if let Some(v) = reg
            .get_f32("r_expAerialPerspective")
            .filter(|v| v.is_finite())
        {
            cfg.aerial_perspective = v.clamp(0.0, 1.0);
        }
        if let Some(v) = reg.get_bool("r_expInteriorLights") {
            cfg.interior_lights = v;
        }
        if let Some(v) = reg.get_bool("r_expDeluxemaps") {
            cfg.deluxemaps = v;
        }
        if let Some(v) = reg.get_str("r_expTonemap") {
            cfg.tonemap = VisualLabTonemap::parse_cvar(v);
        }
        if let Some(v) = reg.get_f32("r_expContrast").filter(|v| v.is_finite()) {
            cfg.contrast = v.clamp(0.8, 1.5);
        }
        if let Some(v) = reg.get_f32("r_expSaturation").filter(|v| v.is_finite()) {
            cfg.saturation = v.clamp(0.5, 1.6);
        }
        if let Some(v) = reg.get_f32("r_expNightLighting").filter(|v| v.is_finite()) {
            cfg.night_lighting = v.clamp(0.0, 1.0);
        }
        if let Some(v) = reg.get_bool("r_expLampShadows") {
            cfg.lamp_shadows = v;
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
                // a fresh normalized String per entry on every match (#337).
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

    /// Returns the graduated enhancement toggles currently configured on `self`.
    #[must_use]
    pub fn graduated_enhancements(&self) -> GraduatedEnhancements {
        GraduatedEnhancements {
            ibl: self.ibl,
            dir_lightgrid: self.dir_lightgrid,
            micro_detail: self.micro_detail,
            multi_scale_normals: self.multi_scale_normals,
            pom: self.pom,
            weather_surfaces: self.weather_surfaces,
            foliage: self.foliage,
            aa_mode: self.aa_mode,
            sharpen_pct: (self.sharpen.clamp(0.0, 1.0) * 100.0).round() as u8,
            patch_subdivisions: self.patch_subdivisions,
            sky_atmosphere: self.sky_atmosphere,
            pbr_sidecars: self.pbr_sidecars,
            alpha_shadows: self.alpha_shadows,
            mip_bias_hundredths: (self.mip_bias.clamp(-1.5, 0.5) * 100.0).round() as i16,
            shadow_filter: self.shadow_filter,
            contact_shadows: self.contact_shadows,
            lightmap_ao_pct: (self.lightmap_ao.clamp(0.0, 1.0) * 100.0).round() as u8,
            hybrid_sun_pct: (self.hybrid_sun.clamp(0.0, 1.0) * 100.0).round() as u8,
            material_realism: self.material_realism,
            aerial_perspective_pct: (self.aerial_perspective.clamp(0.0, 1.0) * 100.0).round() as u8,
            interior_lights: self.interior_lights,
        }
    }

    /// Returns `true` when at least one graduated `ET Gold` enhancement toggle is enabled.
    #[must_use]
    pub fn any_graduated_enabled(&self) -> bool {
        self.ibl
            || self.dir_lightgrid
            || self.micro_detail
            || self.weather_surfaces
            || self.foliage
            || self.sky_atmosphere
            || self.pbr_sidecars
            || self.alpha_shadows
            || self.shadow_filter != VisualLabShadowFilter::Inherit
            || self.lightmap_ao > 0.001
            || self.hybrid_sun > 0.001
            || self.aerial_perspective > 0.001
            || self.night_lighting > 0.001
    }

    /// Computes the active [`EffectiveVisualLab`] state (`#187`, `#13`):
    ///
    /// - `VisualPreset::Classic` and any map listed in `r_expDisabledMaps` strictly bypass every
    ///   feature (both graduated `ET Gold` enhancements and experimental/deprecated opt-ins),
    ///   returning an all-off [`EffectiveVisualLab`].
    /// - Under `VisualPreset::EtGold`, graduated core features run whenever their individual
    ///   cvar is enabled even when `r_expEnabled == 0`.
    /// - Experimental & deprecated features remain strictly gated behind `r_expEnabled == 1`.
    #[must_use]
    pub fn effective(&self, preset: VisualPreset, map_name: Option<&str>) -> EffectiveVisualLab {
        if preset == VisualPreset::Classic || self.is_map_disabled(map_name) {
            return EffectiveVisualLab::default();
        }
        let exp = self.enabled;
        let active = exp || self.any_graduated_enabled();
        if !active {
            return EffectiveVisualLab::default();
        }
        EffectiveVisualLab {
            active: true,
            // Graduated core ET Gold features (#13): active under ET Gold regardless of
            // `r_expEnabled`, individually overrideable via cvars / Custom graphics settings.
            ibl: self.ibl,
            ibl_intensity: self.ibl_intensity,
            dir_lightgrid: self.dir_lightgrid,
            micro_detail: self.micro_detail,
            micro_detail_strength: self.micro_detail_strength,
            weather_surfaces: self.weather_surfaces,
            foliage: self.foliage,
            sky_atmosphere: self.sky_atmosphere,
            pbr_sidecars: self.pbr_sidecars,
            alpha_shadows: self.alpha_shadows,
            shadow_filter: self.shadow_filter,
            lightmap_ao: self.lightmap_ao,
            hybrid_sun: self.hybrid_sun,
            aerial_perspective: self.aerial_perspective,
            night_lighting: self.night_lighting,
            // Deprecated high-cost / low-payoff features: strictly gated behind `r_expEnabled == 1`.
            multi_scale_normals: exp && self.multi_scale_normals,
            pom: exp && self.pom,
            aa_mode: if exp {
                self.aa_mode
            } else {
                VisualLabAaMode::Inherit
            },
            sharpen: if exp { self.sharpen } else { 0.0 },
            patch_subdivisions: if exp { self.patch_subdivisions } else { 0 },
            mip_bias: if exp { self.mip_bias } else { 0.0 },
            contact_shadows: exp && self.contact_shadows,
            material_realism: exp && self.material_realism,
            interior_lights: exp && self.interior_lights,
            deluxemaps: exp && self.deluxemaps,
            // Opt-in experimental features: strictly gated behind `r_expEnabled == 1`.
            volumetric_fog: exp && self.volumetric_fog,
            volumetric_intensity: if exp { self.volumetric_intensity } else { 0.0 },
            light_flicker: exp && self.light_flicker,
            dynamic_shadows: exp && self.dynamic_shadows,
            water_depth: exp && self.water_depth,
            underwater_fx: exp && self.underwater_fx,
            ssr: exp && self.ssr,
            soft_particles: exp && self.soft_particles,
            combat_debris: exp && self.combat_debris,
            particle_lighting: exp && self.particle_lighting,
            water_tessellation: if exp { self.water_tessellation } else { 0 },
            water_waves: exp && self.water_waves,
            volumetric_local_lights: exp && self.volumetric_local_lights,
            motion_blur: if exp { self.motion_blur } else { 0.0 },
            tinted_glass_shadows: exp && self.tinted_glass_shadows,
            mood_preset: if exp {
                self.mood_preset
            } else {
                VisualLabMoodPreset::Map
            },
            ray_tracing: exp && self.ray_tracing,
            lamp_shadows: exp && self.lamp_shadows,
            vrr: exp && self.vrr,
            motion_vectors: exp && self.motion_vectors,
            smooth_animations: exp && self.smooth_animations,
            crt: exp && self.crt,
            crt_curvature: if exp { self.crt_curvature } else { 0.0 },
            crt_scanlines: if exp { self.crt_scanlines } else { 0.0 },
            tonemap: if exp {
                self.tonemap
            } else {
                VisualLabTonemap::Inherit
            },
            contrast_delta: if exp { self.contrast - 1.0 } else { 0.0 },
            saturation_delta: if exp { self.saturation - 1.0 } else { 0.0 },
        }
    }

    /// Counts how many graduated `ET Gold` enhancement toggles are currently turned on.
    #[must_use]
    pub fn graduated_feature_count(&self) -> usize {
        usize::from(self.ibl)
            + usize::from(self.dir_lightgrid)
            + usize::from(self.micro_detail)
            + usize::from(self.weather_surfaces)
            + usize::from(self.foliage)
            + usize::from(self.sky_atmosphere)
            + usize::from(self.pbr_sidecars)
            + usize::from(self.alpha_shadows)
            + usize::from(self.shadow_filter != VisualLabShadowFilter::Inherit)
            + usize::from(self.lightmap_ao > 0.001)
            + usize::from(self.hybrid_sun > 0.001)
            + usize::from(self.aerial_perspective > 0.001)
    }

    /// Counts how many opt-in experimental & deprecated toggles/overrides (gated behind
    /// `r_expEnabled`) are currently turned on.
    #[must_use]
    pub fn experimental_feature_count(&self) -> usize {
        usize::from(self.multi_scale_normals)
            + usize::from(self.pom)
            + usize::from(self.aa_mode != VisualLabAaMode::Inherit)
            + usize::from(self.sharpen > 0.001)
            + usize::from(self.patch_subdivisions > 0)
            + usize::from(self.mip_bias.abs() > 0.001)
            + usize::from(self.contact_shadows)
            + usize::from(self.material_realism)
            + usize::from(self.interior_lights)
            + usize::from(self.deluxemaps)
            + usize::from(self.volumetric_fog)
            + usize::from(self.light_flicker)
            + usize::from(self.dynamic_shadows)
            + usize::from(self.water_depth)
            + usize::from(self.underwater_fx)
            + usize::from(self.ssr)
            + usize::from(self.soft_particles)
            + usize::from(self.combat_debris)
            + usize::from(self.particle_lighting)
            + usize::from(self.water_tessellation > 0)
            + usize::from(self.water_waves)
            + usize::from(self.volumetric_local_lights)
            + usize::from(self.motion_blur > 0.001)
            + usize::from(self.tinted_glass_shadows)
            + usize::from(self.mood_preset != VisualLabMoodPreset::Map)
            + usize::from(self.ray_tracing)
            + usize::from(self.vrr)
            + usize::from(self.motion_vectors)
            + usize::from(self.smooth_animations)
            + usize::from(self.crt)
            + usize::from(self.tonemap != VisualLabTonemap::Inherit)
            + usize::from((self.contrast - 1.0).abs() > 0.001)
            + usize::from((self.saturation - 1.0).abs() > 0.001)
            + usize::from(self.lamp_shadows)
    }

    /// Counts how many individual graduated + experimental toggles/overrides are currently turned
    /// on.
    #[must_use]
    pub fn enabled_feature_count(&self) -> usize {
        self.graduated_feature_count() + self.experimental_feature_count()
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
    pub lightmap_ao: f32,
    pub hybrid_sun: f32,
    pub material_realism: bool,
    pub aerial_perspective: f32,
    pub interior_lights: bool,
    pub deluxemaps: bool,
    pub tonemap: VisualLabTonemap,
    pub contrast_delta: f32,
    pub saturation_delta: f32,
    /// Night lighting realism strength (`0.0..=1.0`, graduated `r_expNightLighting`).
    pub night_lighting: f32,
    /// Lamp model shadows on night maps (experimental `r_expLampShadows`).
    pub lamp_shadows: bool,
}

/// Cached per-frame resolved [`EffectiveVisualLab`] resource (`#337`), refreshed only when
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
/// or [`LoadedMapAssets`] changes (`#337`).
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

/// Resets every `r_exp*` cvar to its default value (`ET Gold` graduated defaults On, opt-in
/// experimental features Off; `#187`, `#13`).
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

/// Startup system registering all Visual Lab `r_exp*` archive cvars (graduated `ET Gold`
/// features On by default; opt-in experimental features Off by default, `#13`).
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
