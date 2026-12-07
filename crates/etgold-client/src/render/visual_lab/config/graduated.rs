//! Graduated `ET Gold` enhancement toggles shared by visual presets, hardware auto-configuration
//! and the Graphics options.

use bevy::prelude::*;
use etgold_cvar::CvarRegistry;

use super::{VisualLabAaMode, VisualLabShadowFilter, read_bool, read_clamped_f32};
use crate::render::presets::VisualPreset;

/// Graduated `ET Gold` enhancement toggles shared across visual presets, hardware
/// auto-configuration, and **Options → SYSTEM → Graphics**.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Reflect)]
pub struct GraduatedEnhancements {
    /// `r_expIbl`: HDR sky-derived IBL + local interior weighting.
    pub ibl: bool,
    /// `r_expDirLightgrid`: Directional BSP lightgrid shading on characters/props.
    pub dir_lightgrid: bool,
    /// `r_expMicroDetail`: Selective close-range procedural micro-detail.
    pub micro_detail: bool,
    /// `r_expMultiScaleNormals`: Multi-scale procedural normals at map load.
    pub multi_scale_normals: bool,
    /// `r_expPom`: Lightweight Parallax Occlusion Mapping on static architectural walls.
    pub pom: bool,
    /// `r_expWeatherSurfaces`: `SkyCeilingMap` rain wetness/ripples & snow frost glint.
    pub weather_surfaces: bool,
    /// `r_expFoliage`: Foliage wind sway & sun backlight translucency.
    pub foliage: bool,
    /// `r_expAaMode`: Crisp post-process AA override (`smaa` in ET Gold).
    pub aa_mode: VisualLabAaMode,
    /// `r_expSharpen`: Contrast Adaptive Sharpening strength in percent (`0..=100`).
    pub sharpen_pct: u8,
    /// `r_expPatchSubdivisions`: Adaptive Bezier patch tessellation tier (`0..=2`).
    pub patch_subdivisions: u8,
    /// `r_expSkyAtmosphere`: Cloud-veiled `q3map_sun` Mie halo & horizon blending.
    pub sky_atmosphere: bool,
    /// `r_expPbrSidecars`: Auto-load installed cosmetic PBR sidecar packs.
    pub pbr_sidecars: bool,
    /// `r_expAlphaShadows`: Alpha-cutout & foliage sun shadows.
    pub alpha_shadows: bool,
    /// `r_expMipBias`: Camera texture LOD bias in hundredths (`-150..=50`).
    pub mip_bias_hundredths: i16,
    /// `r_expShadowFilter`: Directional shadow softness filtering.
    pub shadow_filter: VisualLabShadowFilter,
    /// `r_expContactShadows`: Screen-space sun contact shadows.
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
    /// `r_expNightLighting`: Night lighting realism & bloom strength in percent (`0..=100`).
    pub night_lighting_pct: u8,
    /// `r_expWaterSplashes`: Realistic shader-driven ripples, lacy foam & 3D liquid splash crowns.
    pub water_splashes: bool,
    /// `r_expAmbientParticles`: Camera-local biome-aware ambient spindrift, dust motes, mist & embers.
    pub ambient_particles: bool,
    /// `r_expThermalShimmer`: Depth-aware heat haze above fires/blasts & sunlit desert horizons.
    pub thermal_shimmer: bool,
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
            lightmap_ao_pct: 38,
            hybrid_sun_pct: 72,
            material_realism: false,
            aerial_perspective_pct: 28,
            interior_lights: true,
            night_lighting_pct: 100,
            water_splashes: true,
            ambient_particles: true,
            thermal_shimmer: true,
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
            night_lighting_pct: 0,
            water_splashes: false,
            ambient_particles: false,
            thermal_shimmer: false,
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
    /// Low sun shadows use the single-tap hardware 2×2 PCF like `Mid`: `Inherit` would fall back
    /// to Bevy's default 9-tap Gaussian filter, the costliest option on the weakest tier.
    #[must_use]
    pub const fn lightweight_low() -> Self {
        Self {
            dir_lightgrid: true,
            pbr_sidecars: true,
            shadow_filter: VisualLabShadowFilter::Hardware2x2,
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
        for (name, dst) in [
            ("r_expIbl", &mut self.ibl),
            ("r_expDirLightgrid", &mut self.dir_lightgrid),
            ("r_expMicroDetail", &mut self.micro_detail),
            ("r_expMultiScaleNormals", &mut self.multi_scale_normals),
            ("r_expPom", &mut self.pom),
            ("r_expWeatherSurfaces", &mut self.weather_surfaces),
            ("r_expFoliage", &mut self.foliage),
            ("r_expSkyAtmosphere", &mut self.sky_atmosphere),
            ("r_expPbrSidecars", &mut self.pbr_sidecars),
            ("r_expAlphaShadows", &mut self.alpha_shadows),
            ("r_expContactShadows", &mut self.contact_shadows),
            ("r_expMaterialRealism", &mut self.material_realism),
            ("r_expInteriorLights", &mut self.interior_lights),
            ("r_expWaterSplashes", &mut self.water_splashes),
            ("r_expAmbientParticles", &mut self.ambient_particles),
            ("r_expThermalShimmer", &mut self.thermal_shimmer),
        ] {
            read_bool(reg, name, dst);
        }
        for (name, dst) in [
            ("r_expSharpen", &mut self.sharpen_pct),
            ("r_expLightmapAo", &mut self.lightmap_ao_pct),
            ("r_expHybridSun", &mut self.hybrid_sun_pct),
            ("r_expAerialPerspective", &mut self.aerial_perspective_pct),
            ("r_expNightLighting", &mut self.night_lighting_pct),
        ] {
            if let Some(v) = read_clamped_f32(reg, name, 0.0, 1.0) {
                *dst = (v * 100.0).round() as u8;
            }
        }
        if let Some(v) = reg.get_str("r_expAaMode") {
            self.aa_mode = VisualLabAaMode::parse_cvar(v);
        }
        if let Some(v) = reg.get_i32("r_expPatchSubdivisions") {
            self.patch_subdivisions = v.clamp(0, 2) as u8;
        }
        if let Some(v) = read_clamped_f32(reg, "r_expMipBias", -1.5, 0.5) {
            self.mip_bias_hundredths = (v * 100.0).round() as i16;
        }
        if let Some(v) = reg.get_str("r_expShadowFilter") {
            self.shadow_filter = VisualLabShadowFilter::parse_cvar(v);
        }
    }

    /// Writes all graduated enhancement cvars into `reg`.
    pub fn write_to_cvars(self, reg: &mut CvarRegistry) {
        let hundredths = |v: f32| format!("{:.2}", v / 100.0);
        let _ = reg.set_bool("r_expIbl", self.ibl);
        let _ = reg.set_bool("r_expDirLightgrid", self.dir_lightgrid);
        let _ = reg.set_bool("r_expMicroDetail", self.micro_detail);
        let _ = reg.set_bool("r_expMultiScaleNormals", self.multi_scale_normals);
        let _ = reg.set_bool("r_expPom", self.pom);
        let _ = reg.set_bool("r_expWeatherSurfaces", self.weather_surfaces);
        let _ = reg.set_bool("r_expFoliage", self.foliage);
        let _ = reg.set("r_expAaMode", self.aa_mode.cvar_value());
        let _ = reg.set("r_expSharpen", &hundredths(f32::from(self.sharpen_pct)));
        let _ = reg.set_i32("r_expPatchSubdivisions", i32::from(self.patch_subdivisions));
        let _ = reg.set_bool("r_expSkyAtmosphere", self.sky_atmosphere);
        let _ = reg.set_bool("r_expPbrSidecars", self.pbr_sidecars);
        let _ = reg.set_bool("r_expAlphaShadows", self.alpha_shadows);
        let _ = reg.set(
            "r_expMipBias",
            &hundredths(f32::from(self.mip_bias_hundredths)),
        );
        let _ = reg.set("r_expShadowFilter", self.shadow_filter.cvar_value());
        let _ = reg.set_bool("r_expContactShadows", self.contact_shadows);
        let _ = reg.set(
            "r_expLightmapAo",
            &hundredths(f32::from(self.lightmap_ao_pct)),
        );
        let _ = reg.set(
            "r_expHybridSun",
            &hundredths(f32::from(self.hybrid_sun_pct)),
        );
        let _ = reg.set_bool("r_expMaterialRealism", self.material_realism);
        let _ = reg.set(
            "r_expAerialPerspective",
            &hundredths(f32::from(self.aerial_perspective_pct)),
        );
        let _ = reg.set_bool("r_expInteriorLights", self.interior_lights);
        let _ = reg.set(
            "r_expNightLighting",
            &hundredths(f32::from(self.night_lighting_pct)),
        );
        let _ = reg.set_bool("r_expWaterSplashes", self.water_splashes);
        let _ = reg.set_bool("r_expAmbientParticles", self.ambient_particles);
        let _ = reg.set_bool("r_expThermalShimmer", self.thermal_shimmer);
    }
}

/// Writes the 10 graduated Visual Lab cvars matching `preset` (`ET Gold` defaults vs `Classic`
/// strict Off).
pub fn write_graduated_visual_lab_cvars(reg: &mut CvarRegistry, preset: VisualPreset) {
    GraduatedEnhancements::for_preset(preset).write_to_cvars(reg);
}
