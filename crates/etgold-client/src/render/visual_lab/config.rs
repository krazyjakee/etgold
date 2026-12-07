//! Visual Lab configuration: the `r_exp*` cvar table, graduated `ET Gold`
//! enhancement defaults ([`GraduatedEnhancements`]), [`VisualLabConfig`] mirrored from the cvars,
//! the resolved per-frame [`EffectiveVisualLab`] (graduated vs experimental master switch,
//! Classic bypass, per-map opt-out), and the cvar register / sync / reset / opt-out helpers.

use std::path::PathBuf;

use bevy::prelude::*;
use etgold_cvar::{CvarFlags, CvarRegistry};

use super::{PBR_SIDECAR_SUBDIR, VisualLabRuntimeAssets};
use crate::bridge::net_loop::raw_map_name;
use crate::render::bsp_loader::LoadedMapAssets;
use crate::render::presets::{RenderSettings, VisualPreset};
use crate::ui::CvarStore;

mod graduated;
mod modes;

pub use graduated::{GraduatedEnhancements, write_graduated_visual_lab_cvars};
pub use modes::{VisualLabAaMode, VisualLabMoodPreset, VisualLabShadowFilter, VisualLabTonemap};

/// All Visual Lab cvars and their defaults.
///
/// Calibrated core features graduated into `VisualPreset::EtGold` default On (`"1"` /
/// `"gaussian"`) and run under `ET Gold` even when `r_expEnabled == 0` (strictly bypassed under
/// `VisualPreset::Classic` or `r_expDisabledMaps`). Opt-in experimental features default Off and
/// remain gated behind `r_expEnabled == 1`.
pub const VISUAL_LAB_CVARS: &[(&str, &str)] = &[
    // Experimental master switch & per-map opt-out
    ("r_expEnabled", "0"),
    ("r_expDisabledMaps", ""),
    // Sky-derived HDR IBL (graduated into ET Gold)
    ("r_expIbl", "1"),
    ("r_expIblIntensity", "0.75"),
    // Directional BSP lightgrid (graduated into ET Gold)
    ("r_expDirLightgrid", "1"),
    // Volumetric sun shafts (experimental opt-in)
    ("r_expVolumetricFog", "0"),
    ("r_expVolumetricIntensity", "0.60"),
    // Organic flame flicker & budgeted dynamic shadows (experimental opt-in)
    ("r_expLightFlicker", "0"),
    ("r_expDynamicShadows", "0"),
    // World-space procedural micro-detail (graduated into ET Gold)
    ("r_expMicroDetail", "1"),
    ("r_expMicroDetailStrength", "0.45"),
    // Multi-scale height pre-bake & POM (deprecated opt-in; procedural 512px normals stay active)
    ("r_expMultiScaleNormals", "0"),
    ("r_expPom", "0"),
    // SkyCeilingMap weather wetness/ripples (graduated into ET Gold)
    ("r_expWeatherSurfaces", "1"),
    // Foliage wind sway & backlight (graduated into ET Gold)
    ("r_expFoliage", "1"),
    // Depth-aware water & underwater caustics/ripple (experimental opt-in)
    ("r_expWaterDepth", "0"),
    ("r_expUnderwaterFx", "0"),
    // Screen-space reflections (experimental opt-in)
    ("r_expSsr", "0"),
    // SMAA & CAS sharpening (deprecated opt-in; standard r_antialiasing leads in ET Gold)
    ("r_expAaMode", "inherit"),
    ("r_expSharpen", "0.00"),
    // Adaptive Bezier patch tessellation (deprecated opt-in; stock sub=6 default)
    ("r_expPatchSubdivisions", "0"),
    // Soft depth-blended particles & 3D casings / surface debris (experimental opt-in)
    ("r_expSoftParticles", "0"),
    ("r_expCombatDebris", "0"),
    // Sky-to-fog horizon blending & cloud-veiled sun halo (graduated into ET Gold)
    ("r_expSkyAtmosphere", "1"),
    // Local cosmetic PBR sidecar loader (graduated into ET Gold)
    ("r_expPbrSidecars", "1"),
    // Lit smoke, dust & explosion particles (experimental opt-in)
    ("r_expParticleLighting", "0"),
    // Water mesh subdivision & vertex-animated surface waves (experimental opt-in)
    ("r_expWaterTessellation", "0"),
    ("r_expWaterWaves", "0"),
    // Alpha-cutout & foliage sun shadows (graduated into ET Gold)
    ("r_expAlphaShadows", "1"),
    // Local point-light volumetric scattering (experimental opt-in)
    ("r_expVolumetricLocalLights", "0"),
    // Texture mip bias (deprecated opt-in)
    ("r_expMipBias", "0.00"),
    // Opt-in camera & object motion blur scale (experimental opt-in)
    ("r_expMotionBlur", "0.00"),
    // Shadow softness filtering (graduated) & contact shadows (deprecated opt-in)
    ("r_expShadowFilter", "gaussian"),
    ("r_expContactShadows", "0"),
    // Tinted alpha / stained-glass sun light projections (experimental opt-in)
    ("r_expTintedGlassShadows", "0"),
    // Atmospheric timecycle / mood grading override (experimental opt-in)
    ("r_expMoodPreset", "map"),
    // Hardware ray-traced GI & shadows feasibility gate (experimental opt-in)
    ("r_expRayTracing", "0"),
    // VRR (G-Sync / FreeSync) smart frame pacing & low-latency cap (experimental opt-in)
    ("r_expVrr", "0"),
    // True per-object motion vectors & velocity-aware TAA / motion blur (experimental opt-in)
    ("r_expMotionVectors", "0"),
    // Smooth VFX, viewmodel & character sub-frame animations (experimental opt-in)
    ("r_expSmoothAnimations", "0"),
    // CRT monitor post-process shader (ported from ninja-master crt.frag; experimental opt-in)
    ("r_expCrt", "0"),
    ("r_expCrtCurvature", "0.25"),
    ("r_expCrtScanlines", "0.35"),
    // Graduated lighting/atmosphere & deprecated high-cost extras
    ("r_expLightmapAo", "0.38"),
    ("r_expHybridSun", "0.72"),
    ("r_expMaterialRealism", "0"),
    ("r_expAerialPerspective", "0.28"),
    ("r_expInteriorLights", "1"),
    // Load-time BSP deluxemaps (deprecated opt-in; map reload)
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
    // Realistic shader-driven water splashes, lacy foam & 3D liquid crowns (graduated into ET Gold).
    ("r_expWaterSplashes", "1"),
    // Camera-local biome-aware ambient spindrift, dust motes, mist & embers (graduated into ET Gold).
    ("r_expAmbientParticles", "1"),
    // Depth-aware screen-space thermal shimmer above fires/blasts & desert horizons (graduated).
    ("r_expThermalShimmer", "1"),
];

/// Cvars graduated into the default `VisualPreset::EtGold` preset, as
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
    ("r_expLightmapAo", "0.38", "0.00"),
    ("r_expHybridSun", "0.72", "0.00"),
    ("r_expAerialPerspective", "0.28", "0.00"),
    ("r_expInteriorLights", "1", "0"),
    ("r_expWaterSplashes", "1", "0"),
    ("r_expAmbientParticles", "1", "0"),
    ("r_expThermalShimmer", "1", "0"),
];

/// Returns `true` when `cvar` controls one of the calibrated features graduated into default
/// `VisualPreset::EtGold` rather than an opt-in experimental feature behind
/// `r_expEnabled`.
#[must_use]
pub fn is_graduated_visual_lab_cvar(cvar: &str) -> bool {
    GRADUATED_VISUAL_LAB_CVARS
        .iter()
        .any(|&(name, _, _)| name.eq_ignore_ascii_case(cvar))
}

/// Live configuration mirrored from all `r_exp*` cvars.
#[derive(Resource, Debug, Clone, PartialEq, Reflect)]
#[reflect(Resource)]
pub struct VisualLabConfig {
    /// Master Visual Lab kill-switch (`r_expEnabled`, default `false`).
    pub enabled: bool,
    /// Comma/space-separated lowercase map stems opted out of Visual Lab (`r_expDisabledMaps`).
    pub disabled_maps: String,
    /// Runtime sky-derived IBL cubemap.
    pub ibl: bool,
    /// IBL intensity multiplier (`0.0..=2.0`).
    pub ibl_intensity: f32,
    /// Directional BSP lightgrid shading for characters/weapons/props.
    pub dir_lightgrid: bool,
    /// Volumetric sun shafts & local atmospheric scattering.
    pub volumetric_fog: bool,
    /// Volumetric scattering intensity (`0.0..=2.0`).
    pub volumetric_intensity: f32,
    /// Organic flame/torch light flicker.
    pub light_flicker: bool,
    /// Budgeted dynamic shadows on closest high-priority fire/combat point lights.
    pub dynamic_shadows: bool,
    /// Close-up world-space procedural micro-detail maps.
    pub micro_detail: bool,
    /// Micro-detail strength (`0.0..=1.0`).
    pub micro_detail_strength: f32,
    /// Multi-scale Gaussian procedural normal + height map generation (map reload).
    pub multi_scale_normals: bool,
    /// Lightweight Parallax Occlusion Mapping on static architectural surfaces.
    pub pom: bool,
    /// `SkyCeilingMap`-driven rain wetness/ripples & snow frost glint.
    pub weather_surfaces: bool,
    /// Procedural wind sway & sun backlight translucency on foliage/banners.
    pub foliage: bool,
    /// Depth-aware water absorption & shoreline foam.
    pub water_depth: bool,
    /// Underwater caustics & subtle submerged lens ripple.
    pub underwater_fx: bool,
    /// Screen-Space Reflections on smooth water/ice/metal/wet surfaces.
    pub ssr: bool,
    /// Experimental SMAA / TAA override.
    pub aa_mode: VisualLabAaMode,
    /// Contrast Adaptive Sharpening strength (`0.0..=1.0`, `0.0` = disabled).
    pub sharpen: f32,
    /// Adaptive Bezier patch tessellation tier (`0` = stock, `1` = 1.5x, `2` = 2x).
    pub patch_subdivisions: u8,
    /// Soft depth-blended smoke/fire/explosion particles.
    pub soft_particles: bool,
    /// Procedural 3D brass cylinder casings & surface-matched impact debris.
    pub combat_debris: bool,
    /// Atmospheric sky-to-fog horizon blending & `q3map_sun` halo.
    pub sky_atmosphere: bool,
    /// Local client-side cosmetic PBR sidecar loader (`*_n`, `*_r`, `*_m`, `*_h`).
    pub pbr_sidecars: bool,
    /// Lit smoke, dust & explosion particles (BSP lightgrid + sun + combat lights).
    pub particle_lighting: bool,
    /// Visual-only water mesh subdivision tier (`0` = stock, `1` = medium, `2` = high; map reload).
    pub water_tessellation: u8,
    /// Vertex-animated Gerstner/sinusoidal surface waves on horizontal water.
    pub water_waves: bool,
    /// Alpha-cutout (`AlphaMode::Mask`) & foliage sun shadow casting.
    pub alpha_shadows: bool,
    /// Local point-light volumetric scattering on PVS-budgeted fire/combat lights.
    pub volumetric_local_lights: bool,
    /// Manual camera texture mipmap LOD bias (`-1.5..=0.5`, `0.0` = disabled).
    pub mip_bias: f32,
    /// Opt-in camera & object motion blur scale (`0.0..=1.0`, `0.0` = disabled).
    pub motion_blur: f32,
    /// Camera shadow filtering method override (`inherit`/`hardware2x2`/`gaussian`/`temporal`).
    pub shadow_filter: VisualLabShadowFilter,
    /// Screen-space depth-prepass contact shadows along sun direction.
    pub contact_shadows: bool,
    /// Raster stained/tinted-glass sunlight projection cookies.
    pub tinted_glass_shadows: bool,
    /// Atmospheric timecycle / mood grading preset (`map` = untouched).
    pub mood_preset: VisualLabMoodPreset,
    /// Hardware ray-tracing feasibility gate (auto-bypasses when unsupported / unavailable).
    pub ray_tracing: bool,
    /// VRR (G-Sync / FreeSync) smart frame pacing & low-latency cap (`r_expVrr`).
    pub vrr: bool,
    /// True per-object motion vectors & velocity-aware TAA / motion blur (`r_expMotionVectors`).
    pub motion_vectors: bool,
    /// Frame-rate-independent smooth VFX, viewmodel & character sub-frame animations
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
    /// Realistic shader-driven water splashes, lacy foam & 3D crowns (`r_expWaterSplashes`, graduated).
    pub water_splashes: bool,
    /// Camera-local biome-aware ambient particles (`r_expAmbientParticles`, graduated).
    pub ambient_particles: bool,
    /// Depth-aware screen-space thermal shimmer (`r_expThermalShimmer`, graduated).
    pub thermal_shimmer: bool,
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
            water_splashes: false,
            ambient_particles: false,
            thermal_shimmer: false,
        }
    }
}

impl Default for VisualLabConfig {
    /// Matches [`VISUAL_LAB_CVARS`]: calibrated graduated `ET Gold` Crisp Alpine features default
    /// On, while `r_expEnabled` and every opt-in experimental feature default Off.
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
            water_splashes: g.water_splashes,
            ambient_particles: g.ambient_particles,
            thermal_shimmer: g.thermal_shimmer,
            ..Self::all_off()
        }
    }
}

fn read_bool(reg: &CvarRegistry, name: &str, dst: &mut bool) {
    if let Some(v) = reg.get_bool(name) {
        *dst = v;
    }
}

fn read_clamped_f32(reg: &CvarRegistry, name: &str, lo: f32, hi: f32) -> Option<f32> {
    reg.get_f32(name)
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(lo, hi))
}

const fn is_map_list_separator(c: char) -> bool {
    c == ',' || c == ';' || c.is_ascii_whitespace()
}

/// Sorted, deduplicated canonical map stems of a comma/semicolon/whitespace-separated
/// `r_expDisabledMaps` list.
fn disabled_map_stems(raw: &str) -> Vec<String> {
    let mut entries: Vec<String> = raw
        .split(is_map_list_separator)
        .filter(|s| !s.is_empty())
        .map(raw_map_name)
        .filter(|s| !s.is_empty())
        .collect();
    entries.sort();
    entries.dedup();
    entries
}

fn normalize_disabled_maps(raw: &str) -> String {
    disabled_map_stems(raw).join(",")
}

impl VisualLabConfig {
    /// Reads all `r_exp*` cvars from `reg`.
    #[must_use]
    pub fn from_registry(reg: &CvarRegistry) -> Self {
        let mut cfg = Self::default();
        for (name, dst) in [
            ("r_expEnabled", &mut cfg.enabled),
            ("r_expIbl", &mut cfg.ibl),
            ("r_expDirLightgrid", &mut cfg.dir_lightgrid),
            ("r_expVolumetricFog", &mut cfg.volumetric_fog),
            ("r_expLightFlicker", &mut cfg.light_flicker),
            ("r_expDynamicShadows", &mut cfg.dynamic_shadows),
            ("r_expMicroDetail", &mut cfg.micro_detail),
            ("r_expMultiScaleNormals", &mut cfg.multi_scale_normals),
            ("r_expPom", &mut cfg.pom),
            ("r_expWeatherSurfaces", &mut cfg.weather_surfaces),
            ("r_expFoliage", &mut cfg.foliage),
            ("r_expWaterDepth", &mut cfg.water_depth),
            ("r_expUnderwaterFx", &mut cfg.underwater_fx),
            ("r_expSsr", &mut cfg.ssr),
            ("r_expSoftParticles", &mut cfg.soft_particles),
            ("r_expCombatDebris", &mut cfg.combat_debris),
            ("r_expSkyAtmosphere", &mut cfg.sky_atmosphere),
            ("r_expPbrSidecars", &mut cfg.pbr_sidecars),
            ("r_expParticleLighting", &mut cfg.particle_lighting),
            ("r_expWaterWaves", &mut cfg.water_waves),
            ("r_expAlphaShadows", &mut cfg.alpha_shadows),
            (
                "r_expVolumetricLocalLights",
                &mut cfg.volumetric_local_lights,
            ),
            ("r_expContactShadows", &mut cfg.contact_shadows),
            ("r_expTintedGlassShadows", &mut cfg.tinted_glass_shadows),
            ("r_expRayTracing", &mut cfg.ray_tracing),
            ("r_expVrr", &mut cfg.vrr),
            ("r_expMotionVectors", &mut cfg.motion_vectors),
            ("r_expSmoothAnimations", &mut cfg.smooth_animations),
            ("r_expCrt", &mut cfg.crt),
            ("r_expMaterialRealism", &mut cfg.material_realism),
            ("r_expInteriorLights", &mut cfg.interior_lights),
            ("r_expDeluxemaps", &mut cfg.deluxemaps),
            ("r_expLampShadows", &mut cfg.lamp_shadows),
            ("r_expWaterSplashes", &mut cfg.water_splashes),
            ("r_expAmbientParticles", &mut cfg.ambient_particles),
            ("r_expThermalShimmer", &mut cfg.thermal_shimmer),
        ] {
            read_bool(reg, name, dst);
        }
        for (name, lo, hi, dst) in [
            ("r_expIblIntensity", 0.0, 2.0, &mut cfg.ibl_intensity),
            (
                "r_expVolumetricIntensity",
                0.0,
                2.0,
                &mut cfg.volumetric_intensity,
            ),
            (
                "r_expMicroDetailStrength",
                0.0,
                1.0,
                &mut cfg.micro_detail_strength,
            ),
            ("r_expSharpen", 0.0, 1.0, &mut cfg.sharpen),
            ("r_expMipBias", -1.5, 0.5, &mut cfg.mip_bias),
            ("r_expMotionBlur", 0.0, 1.0, &mut cfg.motion_blur),
            ("r_expCrtCurvature", 0.0, 1.0, &mut cfg.crt_curvature),
            ("r_expCrtScanlines", 0.0, 1.0, &mut cfg.crt_scanlines),
            ("r_expLightmapAo", 0.0, 1.0, &mut cfg.lightmap_ao),
            ("r_expHybridSun", 0.0, 1.0, &mut cfg.hybrid_sun),
            (
                "r_expAerialPerspective",
                0.0,
                1.0,
                &mut cfg.aerial_perspective,
            ),
            ("r_expContrast", 0.8, 1.5, &mut cfg.contrast),
            ("r_expSaturation", 0.5, 1.6, &mut cfg.saturation),
            ("r_expNightLighting", 0.0, 1.0, &mut cfg.night_lighting),
        ] {
            if let Some(v) = read_clamped_f32(reg, name, lo, hi) {
                *dst = v;
            }
        }
        if let Some(v) = reg.get_str("r_expDisabledMaps") {
            cfg.disabled_maps = normalize_disabled_maps(v);
        }
        if let Some(v) = reg.get_str("r_expAaMode") {
            cfg.aa_mode = VisualLabAaMode::parse_cvar(v);
        }
        if let Some(v) = reg.get_str("r_expShadowFilter") {
            cfg.shadow_filter = VisualLabShadowFilter::parse_cvar(v);
        }
        if let Some(v) = reg.get_str("r_expMoodPreset") {
            cfg.mood_preset = VisualLabMoodPreset::parse_cvar(v);
        }
        if let Some(v) = reg.get_str("r_expTonemap") {
            cfg.tonemap = VisualLabTonemap::parse_cvar(v);
        }
        if let Some(v) = reg.get_i32("r_expPatchSubdivisions") {
            cfg.patch_subdivisions = v.clamp(0, 2) as u8;
        }
        if let Some(v) = reg.get_i32("r_expWaterTessellation") {
            cfg.water_tessellation = v.clamp(0, 2) as u8;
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
        let stem = raw_map_name(name);
        if stem.is_empty() {
            return false;
        }
        self.disabled_maps
            .split(is_map_list_separator)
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
                    raw_map_name(entry) == stem
                }
            })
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
            || self.interior_lights
            || self.night_lighting > 0.001
            || self.water_splashes
            || self.ambient_particles
            || self.thermal_shimmer
    }

    /// Computes the active [`EffectiveVisualLab`] state:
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
            // Graduated core ET Gold features: active under ET Gold regardless of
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
            interior_lights: self.interior_lights,
            night_lighting: self.night_lighting,
            water_splashes: self.water_splashes,
            ambient_particles: self.ambient_particles,
            thermal_shimmer: self.thermal_shimmer,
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
            + usize::from(self.interior_lights)
            + usize::from(self.water_splashes)
            + usize::from(self.ambient_particles)
            + usize::from(self.thermal_shimmer)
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
    /// Realistic shader-driven water splashes (`r_expWaterSplashes`, graduated).
    pub water_splashes: bool,
    /// Camera-local biome-aware ambient particles (`r_expAmbientParticles`, graduated).
    pub ambient_particles: bool,
    /// Depth-aware screen-space thermal shimmer (`r_expThermalShimmer`, graduated).
    pub thermal_shimmer: bool,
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

/// Resets every `r_exp*` cvar to its default value (`ET Gold` graduated defaults On, opt-in
/// experimental features Off).
pub fn reset_all_visual_lab_cvars(reg: &mut CvarRegistry) {
    for &(name, default_val) in VISUAL_LAB_CVARS {
        let _ = reg.set(name, default_val);
    }
}

/// Adds or removes `map_name` from `r_expDisabledMaps`.
pub fn toggle_map_disabled_in_cvars(reg: &mut CvarRegistry, map_name: &str) -> bool {
    let stem = raw_map_name(map_name);
    if stem.is_empty() {
        return false;
    }
    let mut entries = disabled_map_stems(reg.get_str("r_expDisabledMaps").unwrap_or(""));
    let now_disabled = match entries.binary_search(&stem) {
        Ok(pos) => {
            entries.remove(pos);
            false
        }
        Err(pos) => {
            entries.insert(pos, stem);
            true
        }
    };
    let _ = reg.set("r_expDisabledMaps", &entries.join(","));
    now_disabled
}

/// Startup system registering all Visual Lab `r_exp*` archive cvars (graduated `ET Gold`
/// features On by default; opt-in experimental features Off by default).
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
